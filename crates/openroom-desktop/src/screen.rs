//! The meeting's screen share: a capture source and one H.264 encoder on their
//! own thread, and the small state machine that claims the room's presenter
//! slot, feeds the encoder's access units to the publisher, and gives the slot
//! back.
//!
//! The capture source is opened *on the capture thread that reads it*, not
//! handed a ready one. The Windows Graphics Capture backend holds a COM
//! apartment, a D3D11 device and a capture session, none of which is safe to
//! move between threads; a factory that runs on the thread that reads the
//! frames keeps the source whole on one apartment. The same reasoning the
//! camera supervisor uses.
//!
//! The wire shape is the browser publisher's: one sendonly video m-line with
//! no simulcast (a screen share is a single stream), tagged Screen beside
//! Camera in the offer. The transport half lives in openroom_client_media::publish;
//! this module owns what the screen's frames are and when the slot is held.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use openroom_client_media::capture::Capture;
use openroom_client_media::encode::{OpenH264Encoder, VideoEncoder};
use openroom_client_media::frame::YuvFrame;
use openroom_client_media::hw_codec::{AutoH264Encoder, HwPolicy};

use crate::settings::{HwEncodeChoice, HwPolicyAtomic, choice_from_atomic};
use openroom_client_media::scale::scaled_to;
use openroom_client_media::screen::fit_even;
use openroom_client_media::screen_source::{CaptureTarget, ScreenSource};
use openroom_client_media::send::{PacketSink, ScreenPacket};
use openroom_client_media::tab_lock::{TabLockGuard, TabLockShared, TabLockState, start_tab_lock};
use openroom_client_media::window_tabs::{
    TabLockIdentity, pid_for_hwnd, settle_verified_title, tab_lock_enabled_from_env,
};

/// The 720p software screen tier: the ceiling box for a software (OpenH264)
/// encode, from the encoder's own tier constant. A 1080p (or larger) display
/// is sent at 720p on this tier; the 1080p box is reserved for a resolved
/// hardware (MF) encode (see ScreenCeiling). Both tiers sit inside the
/// SFU's per-share egress budget (openroom_media::sfu::Config::screen_bps),
/// which is the relay's number and not this encoder's to spend.
pub const SCREEN_WIDTH: u32 = openroom_client_media::encode::SCREEN_720P.0;
/// See SCREEN_WIDTH.
pub const SCREEN_HEIGHT: u32 = openroom_client_media::encode::SCREEN_720P.1;
/// The share's frame rate: 30 fps, a literal here rather than the media
/// crate's screen default. At the 720p software box (and at the 1080p
/// hardware box, on the hardware encoder) the encode fits the 33 ms frame
/// this rate allows; 24 fps left the share visibly choppy on full-motion
/// content. The pacing interval derives from this constant.
pub const SCREEN_FPS: u32 = 30;

/// Which family's ceiling a fitted screen box may reach, resolved from the
/// encoder actually in force: a hardware (MF) encode may use the 1080p box,
/// a software (OpenH264) encode is capped at the 720p box, where its encode
/// fits the frame budget. `Hw1080p` is also the optimistic opening ceiling
/// for the Auto/HardwareOnly policies, before any backend has resolved;
/// the per-frame desired box re-derives the ceiling from the live encoder
/// (see `desired_screen_ceiling` in the send loop), so an Auto fallback to
/// OpenH264 steps the box down through the ordinary resize-recreate branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScreenCeiling {
    Hw1080p,
    Sw720p,
}

impl ScreenCeiling {
    /// The family's ceiling box, from the encoder crate's tier constants so
    /// the two cannot drift apart.
    fn box_max(self) -> (u32, u32) {
        match self {
            Self::Hw1080p => openroom_client_media::encode::SCREEN_1080P,
            Self::Sw720p => (SCREEN_WIDTH, SCREEN_HEIGHT),
        }
    }

    /// The family's tier bitrate at its ceiling box, the cap every
    /// proportional bitrate under this ceiling is finally clamped to.
    /// The hardware clamp is the named 1080p cap (`SCREEN_1080P_CAP_BPS`):
    /// Phase 2 promotes the true 1920x1080 hardware box to that 4 Mbps
    /// cap, which is also the tier curve's anchor (`SCREEN_1080P_BPS`).
    fn tier_bps(self) -> u32 {
        match self {
            Self::Hw1080p => openroom_client_media::encode::SCREEN_1080P_CAP_BPS,
            Self::Sw720p => openroom_client_media::encode::SCREEN_720P_SW_BPS,
        }
    }

    /// The opening ceiling before any backend resolves: software-only is
    /// capped at 720p at once; Auto/HardwareOnly optimistically open at
    /// the 1080p hardware ceiling and step down if the encoder that
    /// builds resolves to OpenH264 instead.
    fn from_choice(choice: HwEncodeChoice) -> Self {
        match choice {
            HwEncodeChoice::Software => Self::Sw720p,
            HwEncodeChoice::Auto | HwEncodeChoice::Hardware => Self::Hw1080p,
        }
    }

    /// The ceiling for a resolved encoder backend name, as reported by
    /// `VideoEncoder::backend` (`"mf-hw"` for Media Foundation hardware,
    /// `"openh264"` for software): only the hardware family earns the
    /// 1080p box, everything else stays at the software ceiling.
    fn from_backend(backend: &str) -> Self {
        if backend == "mf-hw" {
            Self::Hw1080p
        } else {
            Self::Sw720p
        }
    }
}

/// The ceiling the next frame wants: the software ceiling when a step-down
/// has latched (the over-budget guard, or an Auto fallback to OpenH264 that
/// a resize recreate must not re-probe back to hardware), otherwise the
/// live encoder's own family. Pure, so the latch matrix is pinned without
/// a share.
fn desired_screen_ceiling(backend: &str, latched_sw: bool) -> ScreenCeiling {
    if latched_sw {
        ScreenCeiling::Sw720p
    } else {
        ScreenCeiling::from_backend(backend)
    }
}

/// The fit box for a ceiling under the `OPENROOM_SCREEN_MAX_HEIGHT` cap: the
/// family's box, lowered to the cap's height when the cap is below it
/// (the cap can only lower a ceiling, never raise one: Sw stays at most
/// 720p even under a 2160 cap). A lowered box keeps the 16:9 shape of the
/// tier boxes — its width is the capped height times 16/9, floored to an
/// even axis — so a 540 cap on either family is a 960x540 box; `fit_even`
/// then preserves each source's own aspect inside it.
fn ceiling_box(ceiling: ScreenCeiling, env_max_height: Option<u32>) -> (u32, u32) {
    let (max_w, max_h) = ceiling.box_max();
    let h = env_max_height.map_or(max_h, |env| max_h.min(env));
    if h == max_h {
        return (max_w, max_h);
    }
    let w = (((u64::from(h) * 16 / 9) as u32) & !1).max(2);
    (w, h)
}

/// The lowest bitrate any fitted screen box is sent at, whatever its size:
/// proportional bitrate would otherwise starve a small window share.
const SCREEN_MIN_BPS: u32 = 300_000;

/// One tier's bitrate for `pixels`, proportional to encoded pixel area
/// within the tier (`tier_bps` at `tier_pixels`), floored at
/// `SCREEN_MIN_BPS` and capped at the tier bitrate. Integer math: the
/// products are bounded by the fitted box (at most 1920x1080 pixels), so
/// u64 headroom is ample.
fn proportional_bps(pixels: u64, tier_bps: u32, tier_pixels: u64) -> u32 {
    let bps = u64::from(tier_bps).saturating_mul(pixels) / tier_pixels;
    bps.clamp(u64::from(SCREEN_MIN_BPS), u64::from(tier_bps)) as u32
}

/// The bitrate for a fitted box of pixels under a ceiling family. The
/// software family uses its own curve (SCREEN_720P_SW_BPS, 2,500,000 bps
/// at 1280x720) alone: its box never exceeds 720p, and the software
/// encoder needs the higher tier bitrate at that box. The hardware
/// envelope takes the greater of two curves (each capped at its tier
/// bitrate, the result capped at the family tier at the 4 Mbps cap), so
/// the hardware ladder is continuous and never drops as the picture
/// grows: the 720p hardware tier curve (SCREEN_720P_BPS, 1,750,000 bps
/// at 1280x720) and the 1080p tier curve (SCREEN_1080P_BPS, Phase 2:
/// 4,000,000 bps at 1920x1080). At the 4 Mbps anchor the 1080p curve's
/// slope (4,000,000 / 1920x1080 per pixel) exceeds the 720p curve's, so
/// it governs throughout above the floor; the 720p curve remains the
/// continuity guard, and a 720p picture in the hardware box now reads
/// 1,777,777 bps from the 1080p curve instead of exactly 1,750,000.
fn screen_bps_for(pixels: u64, ceiling: ScreenCeiling) -> u32 {
    let (sw_w, sw_h) = openroom_client_media::encode::SCREEN_720P;
    let sw_pixels = u64::from(sw_w) * u64::from(sw_h);
    let bps = match ceiling {
        ScreenCeiling::Sw720p => proportional_bps(
            pixels,
            openroom_client_media::encode::SCREEN_720P_SW_BPS,
            sw_pixels,
        ),
        ScreenCeiling::Hw1080p => {
            let (hw_w, hw_h) = openroom_client_media::encode::SCREEN_1080P;
            proportional_bps(
                pixels,
                openroom_client_media::encode::SCREEN_720P_BPS,
                sw_pixels,
            )
            .max(proportional_bps(
                pixels,
                openroom_client_media::encode::SCREEN_1080P_BPS,
                u64::from(hw_w) * u64::from(hw_h),
            ))
        }
    };
    bps.min(ceiling.tier_bps())
}

/// The encode size and bitrate for a source of `src_w`×`src_h` under a
/// ceiling family and an optional `OPENROOM_SCREEN_MAX_HEIGHT` cap: the source
/// fitted into the family's (possibly env-lowered) box, never upscaled —
/// `fit_even` returns a source already inside the box at its own even
/// size — with the bitrate proportional to the fitted pixel area (see
/// `screen_bps_for`). Pure, so the ceiling/bitrate matrix is pinned by a
/// test rather than by a live share. The env cap is a parameter (parsed
/// once per share, see `parse_screen_max_height`) so this stays pure.
fn encode_box_for(
    src_w: u32,
    src_h: u32,
    ceiling: ScreenCeiling,
    env_max_height: Option<u32>,
) -> (u32, u32, u32) {
    let (max_w, max_h) = ceiling_box(ceiling, env_max_height);
    let (w, h) = fit_even(src_w, src_h, max_w, max_h);
    let pixels = u64::from(w) * u64::from(h);
    (w, h, screen_bps_for(pixels, ceiling))
}

/// How many encoded screen access units may wait for the send thread. Bounded:
/// a screen access unit is large, and the sender drains it within a millisecond,
/// so a queue longer than this is the sender falling behind, not a burst.
pub const SCREEN_QUEUE_CAP: usize = 8;

/// How a share ended on its own: the capture session closed mid-share. Carried
/// to the send thread so it can release the floor and report the loss.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenEnd {
    Lost(String),
    /// A window share ended because its window was closed. No payload: the
    /// dock has one sentence for it, and it is not an error.
    TargetClosed,
    /// A browser-tab share ended because its tab was closed. No payload: the
    /// dock names it, and it is not an error.
    TabClosed,
}

/// What the screen thread sends the send thread: an encoded access unit, or the
/// end of the share. One channel carries both, so the send thread has a single
/// drain point and the order is the order the frames were produced.
pub enum ScreenMsg {
    Packet(ScreenPacket),
    End(ScreenEnd),
    /// The shared window's capture health changed (see [`CaptureHealth`]).
    /// Sent on a transition only, never per probe.
    CaptureHealth(CaptureHealth),
}

/// Whether the window this client is sharing can actually be captured right
/// now. Windows Graphics Capture keeps delivering the last frame of a window
/// that is minimized or fully covered (browsers pause rendering entirely),
/// so a frozen picture would otherwise read as a still slide. The capture
/// thread probes a window share periodically (see `probe_window_capture_health`)
/// and reports transitions; a monitor share is never probed and stays
/// `Active`, so a static slide can never warn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(all(target_os = "windows", feature = "screen-wgc")),
    allow(dead_code)
)] // constructed only by the cfg-gated Win32 probe; unit tests exercise them on every build
pub enum CaptureHealth {
    /// The shared window is up and at least partly visible.
    #[default]
    Active,
    /// The shared window is minimized.
    Minimized,
    /// This client's own windows alone (or jointly with others, where the
    /// others alone would not suffice) fully cover the shared window.
    OccludedBySelf,
    /// Other applications' windows fully cover the shared window.
    OccludedByOther,
    /// The shared window no longer exists. The share's own closed-flow ends
    /// the share; this variant exists for logging and completeness.
    TargetClosed,
    /// The shared browser tab is no longer the showing tab: the tab-lock
    /// holds the share paused (last verified frame only) until the user
    /// returns to the tab or the share ends.
    PausedWrongTab,
}

#[cfg(any(all(target_os = "windows", feature = "screen-wgc"), test))]
/// An axis-aligned rectangle in screen coordinates: `x`/`y` the top-left
/// corner (negative on monitors left of or above the primary), `w`/`h` the
/// size. A non-positive size is an empty rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[cfg(any(all(target_os = "windows", feature = "screen-wgc"), test))]
/// Whether `occluders` together fully cover `target`, exactly: every point
/// of the target lies in at least one occluder, so even a 1 px peek of the
/// target showing makes this `false`. Coordinate compression: clamp every
/// occluder to the target, collect the sorted unique x/y edges of target
/// and clamps, and require each resulting cell to lie in some clamp —
/// exact for rectangles, with no sampling gap. An empty target (zero or
/// negative size) is vacuously covered; occluders that miss the target or
/// have no size contribute nothing. Pure, so the geometry is unit-tested
/// without a window.
pub fn is_rect_fully_covered(target: Rect, occluders: &[Rect]) -> bool {
    if target.w <= 0 || target.h <= 0 {
        return true;
    }
    let tx0 = i64::from(target.x);
    let ty0 = i64::from(target.y);
    let tx1 = tx0 + i64::from(target.w);
    let ty1 = ty0 + i64::from(target.h);
    let mut clamped: Vec<(i64, i64, i64, i64)> = Vec::new();
    let mut xs = vec![tx0, tx1];
    let mut ys = vec![ty0, ty1];
    for occluder in occluders {
        if occluder.w <= 0 || occluder.h <= 0 {
            continue;
        }
        let ox0 = (i64::from(occluder.x)).max(tx0);
        let oy0 = (i64::from(occluder.y)).max(ty0);
        let ox1 = (i64::from(occluder.x) + i64::from(occluder.w)).min(tx1);
        let oy1 = (i64::from(occluder.y) + i64::from(occluder.h)).min(ty1);
        if ox0 >= ox1 || oy0 >= oy1 {
            continue;
        }
        clamped.push((ox0, oy0, ox1, oy1));
        xs.push(ox0);
        xs.push(ox1);
        ys.push(oy0);
        ys.push(oy1);
    }
    if clamped.is_empty() {
        return false;
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    for cells_x in xs.windows(2) {
        for cells_y in ys.windows(2) {
            let (cx0, cx1) = (cells_x[0], cells_x[1]);
            let (cy0, cy1) = (cells_y[0], cells_y[1]);
            let covered = clamped
                .iter()
                .any(|&(ox0, oy0, ox1, oy1)| ox0 <= cx0 && cx1 <= ox1 && oy0 <= cy0 && cy1 <= oy1);
            if !covered {
                return false;
            }
        }
    }
    true
}

#[cfg(any(all(target_os = "windows", feature = "screen-wgc"), test))]
/// The facts a saturation probe measured about the shared window, kept
/// separate from [`classify_capture_health`] so the priority table is
/// unit-tested without a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(all(target_os = "windows", feature = "screen-wgc")),
    allow(dead_code)
)] // constructed only by the cfg-gated Win32 probe; unit tests exercise them on every build
pub struct CaptureHealthFacts {
    pub target_exists: bool,
    pub target_iconic: bool,
    /// This client's own windows alone fully cover the target.
    pub self_rects_cover: bool,
    /// Other applications' windows alone fully cover the target.
    pub others_cover: bool,
    /// All windows above the target together fully cover it.
    pub all_cover: bool,
    /// The tab-lock reports the shared tab is no longer the showing tab.
    pub tab_paused: bool,
}

#[cfg(any(all(target_os = "windows", feature = "screen-wgc"), test))]
/// Classify a probe's facts, in priority order: a gone target is closed; an
/// iconic one is minimized; a tab-lock-paused tab is paused; own windows
/// covering it alone (or jointly,
/// where the others alone would not cover it) occlude by self; any other
/// full cover is by another window; anything partly showing — including a
/// perfectly static, fully visible window — is `Active`.
#[cfg_attr(
    not(all(target_os = "windows", feature = "screen-wgc")),
    allow(dead_code)
)] // constructed only by the cfg-gated Win32 probe; unit tests exercise them on every build
pub(crate) fn classify_capture_health(facts: CaptureHealthFacts) -> CaptureHealth {
    if !facts.target_exists {
        CaptureHealth::TargetClosed
    } else if facts.target_iconic {
        CaptureHealth::Minimized
    } else if facts.tab_paused {
        CaptureHealth::PausedWrongTab
    } else if facts.self_rects_cover || (facts.all_cover && !facts.others_cover) {
        CaptureHealth::OccludedBySelf
    } else if facts.all_cover {
        CaptureHealth::OccludedByOther
    } else {
        CaptureHealth::Active
    }
}

/// Probe a share target's capture health. Only a window-backed target
/// (a window or a browser tab in one) can be
/// minimized or occluded; a monitor share is never probed and stays
/// `Active`, so a static slide never warns.
fn probe_capture_health(target: CaptureTarget, tab_paused: bool) -> CaptureHealth {
    match target {
        CaptureTarget::Window { hwnd, .. } => probe_window_capture_health(hwnd, tab_paused),
        CaptureTarget::BrowserTab { hwnd, .. } => probe_window_capture_health(hwnd, tab_paused),
        _ => CaptureHealth::Active,
    }
}

/// The Windows probe: classify `hwnd` against the windows above it in the
/// z-order. Bounded (64 windows above at most); every failure path reads
/// as `Active` rather than a false warning — the one exception is a target
/// that `IsWindow` itself reports gone, which the classified facts name
/// `TargetClosed` (the share's own closed-flow still ends the share).
#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
fn probe_window_capture_health(hwnd_value: u64, tab_paused: bool) -> CaptureHealth {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GW_HWNDPREV, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowRect,
        GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WS_EX_LAYERED,
    };

    let hwnd: HWND = hwnd_value as HWND;
    // SAFETY: `hwnd` is the picker/WGC handle value for the shared window;
    // `IsWindow` only reads whether the handle still names a window.
    let exists = unsafe { IsWindow(hwnd) != 0 };
    if !exists {
        return classify_capture_health(CaptureHealthFacts {
            target_exists: false,
            ..CaptureHealthFacts::default()
        });
    }
    // SAFETY: same live-window handle as above; `IsIconic` only reads state.
    if unsafe { IsIconic(hwnd) != 0 } {
        return CaptureHealth::Minimized;
    }
    let mut raw = RECT::default();
    // SAFETY: `raw` is a live local the call fills; `hwnd` is the live target.
    if unsafe { GetWindowRect(hwnd, &mut raw) == 0 } {
        // A failed rect read says nothing about the tab lock: keep a
        // known pause (priority below Closed/Minimized, handled above)
        // rather than falsely reporting the share resumed.
        return if tab_paused {
            CaptureHealth::PausedWrongTab
        } else {
            CaptureHealth::Active
        };
    }
    let target_rect = Rect {
        x: raw.left,
        y: raw.top,
        w: raw.right - raw.left,
        h: raw.bottom - raw.top,
    };
    let own_pid = std::process::id();
    let mut self_rects: Vec<Rect> = Vec::new();
    let mut other_rects: Vec<Rect> = Vec::new();
    // SAFETY: `hwnd` is the live target; the chain walk below only reads
    // handles back from `GetWindow` itself.
    let mut above = unsafe { GetWindow(hwnd, GW_HWNDPREV) };
    for _ in 0..64 {
        if above.is_null() {
            break;
        }
        let current = above;
        // SAFETY: `current` is a handle `GetWindow` just returned; asking for
        // its predecessor only reads the z-order chain.
        above = unsafe { GetWindow(current, GW_HWNDPREV) };
        if current == hwnd {
            break;
        }
        // SAFETY: query-only calls on a `GetWindow`-returned handle: each
        // reads visibility, iconic state, cloaking, style or rect without
        // taking ownership of the window.
        if unsafe { IsWindowVisible(current) == 0 } {
            continue;
        }
        if unsafe { IsIconic(current) != 0 } {
            continue;
        }
        let mut cloaked: u32 = 0;
        let hr = unsafe {
            DwmGetWindowAttribute(
                current,
                DWMWA_CLOAKED as u32,
                &mut cloaked as *mut u32 as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
        if hr == 0 && cloaked != 0 {
            continue;
        }
        // Layered windows are skipped entirely: a transparent overlay says
        // nothing reliable about coverage, and guessing would warn falsely.
        let ex_style = unsafe { GetWindowLongPtrW(current, GWL_EXSTYLE) };
        if ex_style & (WS_EX_LAYERED as isize) != 0 {
            continue;
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(current, &mut rect) == 0 } {
            continue;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width < 8 || height < 8 {
            continue;
        }
        let mut pid: u32 = 0;
        // SAFETY: `pid` is a live local the call writes the owning process
        // id into; `current` is a `GetWindow`-returned handle used query-only.
        unsafe {
            GetWindowThreadProcessId(current, &mut pid);
        }
        let rect = Rect {
            x: rect.left,
            y: rect.top,
            w: width,
            h: height,
        };
        if pid == own_pid {
            self_rects.push(rect);
        } else {
            other_rects.push(rect);
        }
    }
    let mut all_rects = self_rects.clone();
    all_rects.extend_from_slice(&other_rects);
    classify_capture_health(CaptureHealthFacts {
        target_exists: true,
        target_iconic: false,
        self_rects_cover: is_rect_fully_covered(target_rect, &self_rects),
        others_cover: is_rect_fully_covered(target_rect, &other_rects),
        all_cover: is_rect_fully_covered(target_rect, &all_rects),
        tab_paused,
    })
}

/// Without the Windows capture backend there is no window to probe, so
/// occlusion stays `Active`; a tab-lock pause is still reported, as it
/// needs no window read.
#[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
fn probe_window_capture_health(_hwnd_value: u64, tab_paused: bool) -> CaptureHealth {
    if tab_paused {
        CaptureHealth::PausedWrongTab
    } else {
        CaptureHealth::Active
    }
}

/// The newest frame this client is sharing, for the local Stage.
///
/// The room's presenter slot is "who is presenting *to* this client", which a
/// client can never be, so the subscriber's decoded frames cannot show a local
/// share. The capture thread publishes the frame it is about to encode here and
/// the meeting screen reads it: the same picture the encoder sends, without a
/// decode round trip through the SFU and back.
#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub generation: u64,
    pub frame: Arc<YuvFrame>,
}

/// Written by the capture thread, read by the UI. `None` when nothing is shared.
pub type PreviewSlot = Arc<std::sync::Mutex<Option<PreviewFrame>>>;

/// Opens a capture source on the thread that will read it, for the display the
/// caller chose. An Arc of a function rather than the source itself, so a source
/// whose backend is not Send (the WGC one) never crosses a thread boundary. It
/// is callable repeatedly, so a stop followed by a start opens a fresh capture.
pub type OpenSource = Arc<dyn Fn(CaptureTarget) -> Result<ScreenSource, String> + Send + Sync>;

/// The screen half of a publisher's setup: the keyframe mask shared with the
/// session, and the factory that opens the capture.
pub struct ScreenOffer {
    pub pli: Arc<AtomicU64>,
    pub open: OpenSource,
}

/// The screen source this run asks for, or `None` when the meeting has no
/// screen to offer.
///
/// An explicit `OPENROOM_SCREEN` always picks the backend through
/// [`ScreenSource::from_env`](openroom_client_media::screen_source::ScreenSource::from_env)
/// (`synthetic`, `fault:open`, `fault:mid`, or `wgc` on a build that has it).
/// Unset opens the real display on a build that can capture - Windows Graphics
/// Capture on `screen-wgc`, the XDG Desktop Portal on `screen-portal` - so an
/// interactive meeting can share without any variable, and no source on a build
/// that cannot capture, where the dock draws the control disabled with
/// `RoomShareUnavailable` rather than offering a test pattern as if it were the
/// desktop.
pub fn source_from_env() -> Option<OpenSource> {
    open_source(std::env::var_os("OPENROOM_SCREEN").is_some())
}

/// The decision behind [`source_from_env`], pure so a test drives both arms
/// without touching the process-global environment.
fn open_source(screen_set: bool) -> Option<OpenSource> {
    if screen_set
        || openroom_client_media::screen_source::SCREEN_WGC
        || openroom_client_media::screen_source::SCREEN_PORTAL
    {
        // `from_target` honours an explicit `OPENROOM_SCREEN` exactly as `from_env`
        // does, so the test and fault backends still ignore the chosen display.
        Some(Arc::new(ScreenSource::from_target))
    } else {
        None
    }
}

/// Parse a `OPENROOM_SCREEN_MAX_HEIGHT` value: the height cap for the screen
/// encode box. Pure, beside the `OPENROOM_SCREEN` seam above, so the clamp is
/// unit-tested without touching the process environment. Blank or
/// non-numeric values are `None` (no cap; the backend family's own ceiling
/// applies); a numeric value is clamped into 360..=2160, so `100` still
/// caps (at 360) and `9999` caps at 2160 — where the family ceiling then
/// wins, since the cap can only lower a box (see `ceiling_box`).
fn parse_screen_max_height(value: Option<&str>) -> Option<u32> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    raw.parse::<u32>().ok().map(|h| h.clamp(360, 2160))
}

/// The `OPENROOM_SCREEN_MAX_HEIGHT` cap for one share, read from the process
/// environment: called once when the share's setup is built (beside the
/// hardware-policy clone it travels with), never per frame.
fn screen_max_height_from_env() -> Option<u32> {
    parse_screen_max_height(std::env::var("OPENROOM_SCREEN_MAX_HEIGHT").ok().as_deref())
}

/// What the screen thread needs at start-up.
pub struct ScreenSetup {
    pub open: OpenSource,
    /// The display this share captures. Passed to `open` on the capture thread.
    pub target: CaptureTarget,
    /// The screen keyframe mask, shared with the publisher session: the session
    /// sets the low bit on an incoming PLI, this thread takes it with a swap.
    pub pli: Arc<AtomicU64>,
    pub honour_pli: bool,
    /// Where this share's media clock starts, in milliseconds since the meeting
    /// began. A second share resumes the same clock: an RTP timestamp that
    /// restarted at zero on the same m-line would look like a jump backwards to
    /// every receiver, and the depacketizer would drop frames until it caught
    /// up.
    pub base_ms: u64,
    pub tx: SyncSender<ScreenMsg>,
    /// Where the captured frame is published for the local Stage. Cleared by the
    /// runtime when the share ends, so a stale picture cannot outlive it.
    pub preview: PreviewSlot,
    /// The screen encoder's hardware policy, shared with the UI thread
    /// through the settings screen: the send loop resolves the choice from
    /// this atomic at encoder-build time and recreates the encoder when it
    /// changes mid-share.
    pub hw_policy: HwPolicyAtomic,
    /// The `OPENROOM_SCREEN_MAX_HEIGHT` cap for this share, parsed once when the
    /// setup was built (`parse_screen_max_height`): a further ceiling that
    /// can only lower the backend family's box, never raise it. Threaded
    /// into every `encode_box_for` call of the share.
    pub env_max_height: Option<u32>,
}

/// A handle to the screen thread. Dropping it stops the thread and joins it,
/// which drops the capture source and the encoder: the one way a share's
/// capture is released.
pub struct ScreenSend {
    /// Told to the capture thread: the share is over, return. The channel's
    /// own disconnect would also end it, but the runtime owns the receiver and
    /// may outlive this handle, so the end is stated rather than inferred from
    /// a queue that a running source never drains.
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ScreenSend {
    /// Start the capture-and-encode thread. The source is opened inside it.
    pub fn start(setup: ScreenSetup) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("zr-screen-send".into())
            .spawn(move || screen_worker(setup, flag))
            .map_err(|e| format!("cannot start the screen send thread: {e}"))?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }

    /// Stop the thread and wait for it to release the capture. Idempotent.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ScreenSend {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Read and clear the screen keyframe-request bit.
///
/// The bit is the seam between the session's thread (which sets it on an
/// incoming RTCP PLI/FIR) and this capture thread (which takes it): reading
/// clears it, so one set bit becomes one forced keyframe and a storm cannot
/// stack. `honour_pli` is false when the meeting had no screen to publish, in
/// which case the bit is left for nobody.
fn take_keyframe_request(pli: &AtomicU64, honour_pli: bool) -> bool {
    honour_pli && pli.swap(0, Ordering::AcqRel) != 0
}

/// The end a source that reports itself closed (or is found closed right after
/// it opened) has reached. A window share ends because the window was closed,
/// which is the user's own act and carries no error; a display share ends for a
/// reason of its own, which the caller supplies as the sentence to show.
fn closed_end(target: CaptureTarget, display_reason: &str) -> ScreenEnd {
    if matches!(
        target,
        CaptureTarget::Window { .. } | CaptureTarget::BrowserTab { .. }
    ) {
        ScreenEnd::TargetClosed
    } else {
        ScreenEnd::Lost(display_reason.to_string())
    }
}

/// The screen thread: open the source, fit every frame into the ceiling
/// box for the encoder in force, and encode at the share's rate.
///
/// Opening and encoding happen here, and the frames cross a bounded channel.
/// The pull is paced to a deadline one frame interval apart, not to a sleep
/// after each pull: `WgcScreen::frame` is a non-blocking try, so adding a fixed
/// sleep to its own cost would double the period and halve the share's real
/// rate. The access unit's timestamp is the wall clock of its capture, so a slow
/// encode reports the gap it actually had rather than the rate the loop aimed
/// for. A pull that has no new frame simply waits; a slow encode must drop a
/// stale frame rather than build a backlog, which the bounded channel enforces
/// (a full queue refuses the newest access unit instead of growing).
fn screen_worker(setup: ScreenSetup, stop: Arc<AtomicBool>) {
    let ScreenSetup {
        open,
        target,
        pli,
        honour_pli,
        base_ms,
        tx,
        preview,
        hw_policy,
        env_max_height,
    } = setup;
    let source = match open(target.clone()) {
        Ok(source) => source,
        Err(e) => {
            let _ = tx.send(ScreenMsg::End(ScreenEnd::Lost(e)));
            return;
        }
    };
    screen_send_loop(
        source,
        SendLoop {
            target,
            pli: &pli,
            honour_pli,
            base_ms,
            tx: &tx,
            preview: &preview,
            stop: &stop,
            hw_policy: &hw_policy,
            env_max_height,
        },
    );
}

/// The borrowed pieces of a share the send loop reads and writes: the
/// keyframe-request bit, the send channel, the preview slot and the stop
/// flag, plus the values that stamp its packets. Bundled so the loop's own
/// signature carries only the source it owns.
struct SendLoop<'a> {
    target: CaptureTarget,
    pli: &'a AtomicU64,
    honour_pli: bool,
    base_ms: u64,
    tx: &'a SyncSender<ScreenMsg>,
    preview: &'a PreviewSlot,
    stop: &'a AtomicBool,
    hw_policy: &'a HwPolicyAtomic,
    env_max_height: Option<u32>,
}

/// Map the settings screen's encode choice onto the media crate's hardware
/// policy. The settings module owns the wire codes; this is the one place
/// the desktop app reads them as a policy.
fn hw_policy_for(choice: HwEncodeChoice) -> HwPolicy {
    match choice {
        HwEncodeChoice::Auto => HwPolicy::Auto,
        HwEncodeChoice::Hardware => HwPolicy::HardwareOnly,
        HwEncodeChoice::Software => HwPolicy::SoftwareOnly,
    }
}

/// Build the screen encoder for one fitted box under a resolved policy:
/// plain OpenH264 for the software choice, the Auto wrapper (which
/// resolves its own backend under Auto, and refuses to fall back under
/// HardwareOnly) otherwise. Test builds pass the Software choice (see the
/// ScreenRuntime test callers): the runtime tests drive fake sources and
/// assert runtime logic, and depending on the host GPU encode driver
/// there made the whole desktop suite crash in unrelated later tests
/// after enough hardware MFT create/destroy cycles in one process. The
/// hardware path itself is covered end-to-end in the media crate. Returns
/// the encoder boxed behind the trait plus the backend name and the MF
/// friendly name (when in force) for the telemetry line: the Auto
/// wrapper's resolved name on the policy path, or the fixed software
/// name on the software path.
/// A built screen encoder with its backend tag and MF friendly name.
type BuiltScreenEncoder = Result<
    (Box<dyn VideoEncoder>, &'static str, Option<String>),
    openroom_client_media::encode::EncodeError,
>;

fn build_screen_encoder(
    policy: HwPolicy,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> BuiltScreenEncoder {
    match policy {
        HwPolicy::SoftwareOnly => {
            let encoder = OpenH264Encoder::screen_encoder(width, height, fps, bitrate_bps)?;
            // FnF-7: the operator asked for software-only, so name that reason
            // explicitly on the screen slot too. Without this line the
            // `OPENROOM_HW_VIDEO=0` run was silent about encode, because this arm
            // never reaches `AutoH264Encoder`'s own `reason = "env_disabled"`
            // branch.
            tracing::info!(
                reason = "env_disabled",
                "screen: video encode on OpenH264 (OPENROOM_HW_VIDEO=0 disabled hardware)"
            );
            Ok((Box::new(encoder), "openh264", None))
        }
        HwPolicy::Auto | HwPolicy::HardwareOnly => {
            let encoder = AutoH264Encoder::screen_encoder_with_policy(
                policy,
                width,
                height,
                fps,
                bitrate_bps,
            )?;
            let backend = encoder.backend();
            let mft_name = encoder.selected_mft_name().map(str::to_string);
            Ok((Box::new(encoder), backend, mft_name))
        }
    }
}

/// The tab-lock guard handle the send loop owns: the shared probe state and
/// the guard that stops it on drop.
type TabLockSharedHandle = (Arc<TabLockShared>, TabLockGuard);

/// What the tab-lock gate does with one captured frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabGateHit {
    /// Encode live, as a share with no gate does.
    Encode,
    /// Hold this frame while the showing tab is being verified.
    DropPending,
    /// Hold live frames while another tab shows; keepalive only.
    DropPaused,
    /// The locked tab is closed: end the share as TabClosed.
    EndTabClosed,
}

/// The gate decision for one frame, from the tab-lock state and the two
/// mismatch witnesses. Closed and paused are the state's own word; pending
/// holds; active encodes only when neither witness disagrees with the
/// verified snapshot. Pure, so the matrix is unit-tested without a share.
fn tab_gate_decision(
    state: TabLockState,
    epoch_mismatch: bool,
    title_mismatch: bool,
) -> TabGateHit {
    match state {
        TabLockState::TabClosed => TabGateHit::EndTabClosed,
        TabLockState::PausedWrongTab => TabGateHit::DropPaused,
        TabLockState::PendingVerify => TabGateHit::DropPending,
        TabLockState::Active => {
            if epoch_mismatch || title_mismatch {
                TabGateHit::DropPending
            } else {
                TabGateHit::Encode
            }
        }
    }
}

/// Read a window title into a buffer as UTF-16, returning the length
/// written (0 when the read fails or there is no backend).
#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
fn read_window_title_utf16(hwnd: u64, buf: &mut [u16]) -> usize {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    if buf.is_empty() {
        return 0;
    }
    // SAFETY: buf is a live, writable slice of buf.len() u16s for the call,
    // and hwnd is the shared tab's window handle value from enumeration;
    // GetWindowTextW writes at most buf.len() code units and takes no
    // ownership of the handle.
    let written = unsafe { GetWindowTextW(hwnd as HWND, buf.as_mut_ptr(), buf.len() as i32) };
    if written < 0 {
        0
    } else {
        (written as usize).min(buf.len())
    }
}

/// Without the Windows capture backend there is no title to read, so the
/// title witness never disagrees (length 0).
#[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
fn read_window_title_utf16(_hwnd: u64, _buf: &mut [u16]) -> usize {
    0
}
/// The capture-and-encode loop on the thread that opened `source`: fit every
/// frame into the ceiling box for the encoder in force, encode it, and pace
/// the pull at the share rate.
///
/// Generic over the capture source so a test double can drive the same loop
/// (per-frame sizes, then a close) that production drives with a
/// `ScreenSource`; the source itself never leaves this thread either way.
/// A source born closed ends here exactly as it did inline: the caller has
/// already reported an open *failure*, this reports a share whose target
/// died in the instant after opening.
fn screen_send_loop<S: Capture>(mut source: S, loop_args: SendLoop<'_>) {
    let SendLoop {
        target,
        pli,
        honour_pli,
        base_ms,
        tx,
        preview,
        stop,
        hw_policy,
        env_max_height,
    } = loop_args;
    if !source.is_open() {
        // Opened and already closed: a window the user destroyed in that
        // instant is the same event as one closed mid-share, not a failure to
        // open, so it gets the same neutral end.
        let _ = tx.send(ScreenMsg::End(closed_end(
            target,
            "the display would not open",
        )));
        return;
    }

    // The choice the opening encoder is built under, resolved from the
    // shared atomic now: the per-frame policy check below compares against
    // it, so a flip is noticed exactly when it is first observed. It also
    // seeds the opening ceiling, optimistically hardware for Auto /
    // HardwareOnly (no backend has resolved yet; the first frame's desired
    // box re-derives the ceiling from the built encoder and steps down if
    // it resolved to OpenH264), software for SoftwareOnly.
    let mut encoder_choice = choice_from_atomic(hw_policy);
    // The encode size is the source's own, fitted into the ceiling box: a
    // 4K, QHD or 1080p display is sent at 720p on the software ceiling and
    // at 1080p on the hardware ceiling, a smaller one at its own size
    // (never upscaled), with the bitrate proportional to the fitted size
    // (see `encode_box_for`). The target is given to the source as well, so
    // a capture backend that can convert while the pixels are still BGRA
    // averages the downscale instead of dropping pixels; a source that
    // ignores it is scaled below.
    let (src_w, src_h) = source.dimensions();
    let (mut w, mut h, mut bps) = encode_box_for(
        src_w,
        src_h,
        ScreenCeiling::from_choice(encoder_choice),
        env_max_height,
    );
    source.set_target_size(w, h);
    let (mut encoder, backend, mft_name) =
        match build_screen_encoder(hw_policy_for(encoder_choice), w, h, SCREEN_FPS, bps) {
            Ok(pair) => pair,
            Err(e) => {
                let _ = tx.send(ScreenMsg::End(ScreenEnd::Lost(format!(
                    "the screen encoder would not build: {e}"
                ))));
                return;
            }
        };
    tracing::info!(backend = %backend, mft = %mft_name.as_deref().unwrap_or("-"), "screen encode backend selected");

    // Tab-lock gate (browser-tab shares only, env-gated in the media crate):
    // the guard lives in this function's scope, so its Drop joins the guard
    // thread on every exit path below (disconnected, tab-closed end,
    // source-closed end, stop). Window and monitor shares never build one
    // and run the loop exactly as before.
    let mut tab_lock: Option<TabLockSharedHandle> = None;
    if let CaptureTarget::BrowserTab {
        hwnd,
        browser_name,
        tab_title,
        runtime_id,
        ..
    } = &target
        && tab_lock_enabled_from_env()
    {
        let identity = TabLockIdentity::new(
            *hwnd,
            pid_for_hwnd(*hwnd),
            browser_name,
            tab_title,
            runtime_id.clone(),
        );
        let verified = settle_verified_title(*hwnd);
        tab_lock = Some(start_tab_lock(identity, verified));
    }
    // Gate state: the last frame encoded live (the keepalive source while
    // paused), the verified-title snapshot cache (version seeded to force
    // the first snapshot), and the pending/keepalive rate-limit stamps.
    let mut last_valid_frame: Option<Arc<YuvFrame>> = None;
    let mut verified_title_cache: Vec<u16> = Vec::new();
    let mut verified_title_version: u64 = u64::MAX;
    let mut pending_seen_at: Option<Instant> = None;
    let mut last_pending_signal: Option<Instant> = None;
    let mut last_pending_warn: Option<Instant> = None;
    let mut last_keepalive_at: Option<Instant> = None;
    let mut tab_lock_drops: u64 = 0;

    // The capture interval is governed by the ScreenGovernor declared
    // here: it starts at the base SCREEN_FPS cadence and is re-derived
    // after every encode attempt by the governor call below; the pacer
    // at the bottom of the loop consumes it. The governor lives for the
    // whole loop, is not reset with the window counters below, and is
    // reset only where the encoder is rebuilt.
    let mut governor = ScreenGovernor::new();
    let mut interval_secs = governor.interval_secs();
    let mut interval = Duration::from_secs_f64(interval_secs);
    let started = Instant::now();
    let mut next = Instant::now();
    let mut index: u64 = 0;
    // PLI debounce state: when the last forced keyframe went out, and whether
    // a request arrived inside the debounce window and is still owed one.
    let mut last_forced: Option<Instant> = None;
    let mut pending_force = false;
    // The previous frame's own (unfitted) size: a change in it forces an IDR
    // on the transition frame even when the fitted box is unchanged.
    let mut prev_raw_size: Option<(u32, u32)> = None;
    // Whether the current run of encode errors has already been logged, so a
    // failing encoder warns once per run instead of once per frame.
    let mut encode_error_warned = false;
    // The policy choice a failed rebuild was last warned about, so a choice
    // the host cannot build warns once while the loop keeps retrying it per
    // frame behind the scenes.
    let mut policy_warned_for: Option<HwEncodeChoice> = None;
    // Step-down state for the desired ceiling, living for this share
    // session only. `backend_latched_sw` latches once an Auto/HardwareOnly
    // encoder is observed resolved to software (built that way, or
    // runtime-demoted inside AutoH264Encoder), so the resize recreate that
    // steps the box down cannot re-probe hardware and bounce it back up;
    // only an explicit policy flip clears it, re-probing on purpose.
    // `guard_latched_sw` latches when the over-budget guard trips and is
    // never cleared within the share. `over_budget_streak` counts
    // consecutive over-budget encodes feeding the guard.
    let mut backend_latched_sw = false;
    let mut guard_latched_sw = false;
    let mut over_budget_streak: u32 = 0;
    let mut last_log = Instant::now();
    // Capture-health probe state (window shares only): when the target was
    // last probed, and the health last reported, so a transition logs and
    // sends exactly once instead of per probe.
    let mut last_health_probe: Option<Instant> = None;
    let mut capture_health = CaptureHealth::Active;
    // Window counters for the 10 s telemetry line. All of them reset when the
    // line is emitted; the one that is not a counter (encode_ms_last) also
    // resets, so a quiet window reports 0.00 rather than the last value of a
    // busier one.
    let mut wgc_frames: u64 = 0;
    let mut wgc_none: u64 = 0;
    let mut encoded_frames: u64 = 0;
    let mut queue_full_drops: u64 = 0;
    let mut encode_skipped_rc: u64 = 0;
    let mut encode_errors: u64 = 0;
    let mut encode_calls: u64 = 0;
    let mut encode_ms_total = Duration::ZERO;
    let mut encode_ms_last: f64 = 0.0;
    let mut window_bytes: u64 = 0;
    let mut scaled: u64 = 0;
    let mut recreates: u64 = 0;
    let mut pli_wanted: u64 = 0;
    let mut pli_suppressed: u64 = 0;
    let mut pli_keyframes: u64 = 0;
    while !stop.load(Ordering::Acquire) {
        match source.frame(started.elapsed()) {
            Some(frame) => {
                wgc_frames += 1;
                // The capture clock is read the moment the picture arrives, not
                // when the encoder is done: an access unit is timed by when it
                // was captured, so a slow encode reports the gap it actually
                // had instead of re-dating every frame to its own encode time.
                let captured = started.elapsed();
                let raw_size = (frame.width, frame.height);
                let raw_changed = prev_raw_size.is_some_and(|prev| prev != raw_size);
                prev_raw_size = Some(raw_size);
                // A frame whose fitted size no longer matches the encoder's
                // recreates it: a resized window or display must not be encoded
                // into the old box (distorted) or upscaled into it. The new
                // encoder's first encode is an IDR on its own, so no force bit
                // is needed for this frame, and that IDR also satisfies any
                // pending PLI — hence the debounce stamp and the cleared
                // pending flag. `bps` is a function of the fitted size, so
                // comparing the tuple is comparing the dims, with the tier
                // kept alongside them. On failure the old encoder and size
                // stay in force and this frame is encoded at the old size.
                //
                // The desired ceiling follows the encoder currently in
                // force, so an Auto encoder that resolved (or runtime-
                // demoted) to OpenH264 steps the box down to the software
                // ceiling here — through this same recreate branch — while
                // a latched step-down (backend latch or over-budget guard)
                // holds it at 720p even if a recreate re-resolves hardware.
                if encoder_choice != HwEncodeChoice::Software && encoder.backend() != "mf-hw" {
                    backend_latched_sw = true;
                }
                let desired_ceiling = desired_screen_ceiling(
                    encoder.backend(),
                    guard_latched_sw || backend_latched_sw,
                );
                let (nw, nh, nbps) =
                    encode_box_for(frame.width, frame.height, desired_ceiling, env_max_height);
                if (nw, nh, nbps) != (w, h, bps) {
                    let resized_choice = choice_from_atomic(hw_policy);
                    match build_screen_encoder(
                        hw_policy_for(resized_choice),
                        nw,
                        nh,
                        SCREEN_FPS,
                        nbps,
                    ) {
                        Ok((new_encoder, _, _)) => {
                            if resized_choice != encoder_choice {
                                // A policy flip landing with this resize
                                // re-probes the backend on purpose; the
                                // backend latch re-arms on a later frame if
                                // the new encoder still resolves software.
                                backend_latched_sw = false;
                            }
                            encoder = new_encoder;
                            encoder_choice = resized_choice;
                            source.set_target_size(nw, nh);
                            w = nw;
                            h = nh;
                            bps = nbps;
                            // A rebuilt encoder re-learns its encode cost
                            // from warm-up (its first encode is an IDR),
                            // so the governor resets and the cadence
                            // returns to the base rung until the new
                            // encoder's cost has been re-measured.
                            governor.reset();
                            interval_secs = governor.interval_secs();
                            interval = Duration::from_secs_f64(interval_secs);
                            recreates += 1;
                            encode_error_warned = false;
                            last_forced = Some(Instant::now());
                            pending_force = false;
                        }
                        Err(e) => {
                            encode_errors += 1;
                            if !encode_error_warned {
                                tracing::warn!(
                                    error = %e,
                                    "screen encoder recreation failed; keeping the previous size"
                                );
                                encode_error_warned = true;
                            }
                        }
                    }
                }
                // A settings policy flip recreates the encoder at the
                // current fitted size, exactly as a resize does: the new
                // encoder's first encode is an IDR, and the forced stamp
                // plus pending flag keep the debounce honest for the PLIs
                // that follow. On failure the old encoder and its choice
                // stay in force and the atomic is polled again next frame
                // (warned once per choice, not once per frame).
                //
                // Negative control for the primary: deleting this block
                // leaves the opening encoder running for the whole share,
                // which the policy-swap test below then fails on (no
                // post-flip keyframe).
                let want_choice = choice_from_atomic(hw_policy);
                if want_choice != encoder_choice {
                    match build_screen_encoder(hw_policy_for(want_choice), w, h, SCREEN_FPS, bps) {
                        Ok((new_encoder, new_backend, _)) => {
                            encoder = new_encoder;
                            encoder_choice = want_choice;
                            // An explicit flip re-probes the backend on
                            // purpose: clear the backend latch so the next
                            // frame's desired box follows the new encoder.
                            // The over-budget guard latch stays: it holds
                            // for the rest of the share session.
                            backend_latched_sw = false;
                            // As on a resize rebuild, the new encoder
                            // re-learns its encode cost from warm-up.
                            governor.reset();
                            interval_secs = governor.interval_secs();
                            interval = Duration::from_secs_f64(interval_secs);
                            policy_warned_for = None;
                            encode_error_warned = false;
                            recreates += 1;
                            last_forced = Some(Instant::now());
                            pending_force = true;
                            tracing::info!(
                                backend = %new_backend,
                                policy = ?want_choice,
                                "screen encoder rebuilt for a hardware policy change"
                            );
                        }
                        Err(e) => {
                            encode_errors += 1;
                            if policy_warned_for != Some(want_choice) {
                                tracing::warn!(
                                    error = %e,
                                    policy = ?want_choice,
                                    "screen encoder policy rebuild failed; keeping the current encoder"
                                );
                                policy_warned_for = Some(want_choice);
                            }
                        }
                    }
                }
                // A source that honoured the target (WGC) hands back the box
                // size already; one that did not (the synthetic doubles) is
                // rescaled here. Re-assert the target afterwards: a pool
                // recreate may have cleared it while the fitted box stayed
                // the same, and this resumes the BGRA fit path (a no-op for
                // target-ignoring sources).
                let frame = if (frame.width, frame.height) == (w, h) {
                    frame
                } else {
                    scaled += 1;
                    scaled_to(&frame, w, h)
                };
                source.set_target_size(w, h);
                // Publish the frame for the local Stage before encoding it. The
                // encoder reads a borrow and the preview wants the same picture,
                // so one Arc is shared rather than a second copy of the planes;
                // the generation is the capture index, so the UI can tell a new
                // share frame from a redraw of the same one.
                let frame = Arc::new(frame);
                if let Ok(mut slot) = preview.lock() {
                    *slot = Some(PreviewFrame {
                        generation: index,
                        frame: Arc::clone(&frame),
                    });
                }
                // Tab-lock gate: decide this frame's fate before any encode.
                // Only a browser-tab share with the env gate on has a lock;
                // every other share decides Encode and runs as before. Held
                // frames fall through to pacing and telemetry below; they are
                // never sent and never become the last valid frame.
                let mut gate_was_active = false;
                let gate_decision = if let Some((shared, _guard)) = tab_lock.as_ref() {
                    let _ = shared.snapshot_verified_title(
                        &mut verified_title_cache,
                        &mut verified_title_version,
                    );
                    let tab_hwnd = match &target {
                        CaptureTarget::BrowserTab { hwnd, .. } => *hwnd,
                        _ => 0,
                    };
                    let mut title_buf = [0u16; 512];
                    let title_len = read_window_title_utf16(tab_hwnd, &mut title_buf);
                    let title_mismatch =
                        title_len > 0 && title_buf[..title_len] != verified_title_cache[..];
                    let epoch_mismatch = shared.selection_epoch() != shared.verified_epoch();
                    let gate_state = shared.state();
                    gate_was_active = gate_state == TabLockState::Active;
                    tab_gate_decision(gate_state, epoch_mismatch, title_mismatch)
                } else {
                    TabGateHit::Encode
                };
                if gate_decision == TabGateHit::EndTabClosed {
                    let _ = tx.send(ScreenMsg::End(ScreenEnd::TabClosed));
                    return;
                }
                if gate_decision == TabGateHit::DropPending {
                    let now_gate = Instant::now();
                    if gate_was_active && let Some((shared, _guard)) = tab_lock.as_ref() {
                        let _ = shared.begin_pending();
                    }
                    let pending_since = *pending_seen_at.get_or_insert(now_gate);
                    if last_pending_signal
                        .is_none_or(|at| now_gate.duration_since(at) >= Duration::from_millis(250))
                    {
                        if let Some((shared, _guard)) = tab_lock.as_ref() {
                            shared.signal_probe();
                        }
                        last_pending_signal = Some(now_gate);
                    }
                    if now_gate.duration_since(pending_since) >= Duration::from_millis(1500)
                        && last_pending_warn
                            .is_none_or(|at| now_gate.duration_since(at) >= Duration::from_secs(5))
                    {
                        tracing::warn!(
                            "tab-lock pending verification >1500ms; holding frames (privacy)"
                        );
                        last_pending_warn = Some(now_gate);
                    }
                    tab_lock_drops += 1;
                } else if gate_decision == TabGateHit::DropPaused {
                    // Paused: no live encode. Re-encode the last verified
                    // frame on PLI (debounced like live) and on the keepalive
                    // cadence, so receivers hold a picture that is still the
                    // shared tab's. A size mismatch skips this tick whole:
                    // the encoder cannot take the stale box, and the PLI bit
                    // stays unread for a tick whose box matches again.
                    if let Some(valid) = last_valid_frame.clone() {
                        if (valid.width, valid.height) == (w, h) {
                            let now_i = Instant::now();
                            let fresh_pli = take_keyframe_request(pli, honour_pli);
                            if fresh_pli {
                                pli_wanted += 1;
                            }
                            let want_force = fresh_pli || pending_force;
                            let pli_force = want_force && admit_screen_keyframe(last_forced, now_i);
                            if pli_force {
                                last_forced = Some(now_i);
                                pending_force = false;
                                pli_keyframes += 1;
                                match encoder.encode(&valid, true) {
                                    Ok(Some(encoded)) => {
                                        encode_error_warned = false;
                                        encoded_frames += 1;
                                        window_bytes += encoded.bytes.len() as u64;
                                        let packet = ScreenPacket {
                                            bytes: encoded.bytes,
                                            rtp_ms: base_ms + started.elapsed().as_millis() as u64,
                                            keyframe: encoded.keyframe,
                                        };
                                        match tx.try_send(ScreenMsg::Packet(packet)) {
                                            Ok(()) => {}
                                            Err(TrySendError::Disconnected(_)) => return,
                                            Err(TrySendError::Full(_)) => {
                                                queue_full_drops += 1;
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        encode_error_warned = false;
                                        encode_skipped_rc += 1;
                                    }
                                    Err(e) => {
                                        encode_errors += 1;
                                        if !encode_error_warned {
                                            tracing::warn!(error = %e, "screen encode failed; dropping the frame");
                                            encode_error_warned = true;
                                        }
                                    }
                                }
                                last_keepalive_at = Some(now_i);
                            } else {
                                if fresh_pli {
                                    pli_suppressed += 1;
                                }
                                pending_force = want_force;
                            }
                            let due = last_keepalive_at
                                .is_none_or(|at| now_i.duration_since(at) >= TAB_LOCK_KEEPALIVE);
                            if !pli_force && due {
                                match encoder.encode(&valid, false) {
                                    Ok(Some(encoded)) => {
                                        encode_error_warned = false;
                                        encoded_frames += 1;
                                        window_bytes += encoded.bytes.len() as u64;
                                        let packet = ScreenPacket {
                                            bytes: encoded.bytes,
                                            rtp_ms: base_ms + started.elapsed().as_millis() as u64,
                                            keyframe: encoded.keyframe,
                                        };
                                        match tx.try_send(ScreenMsg::Packet(packet)) {
                                            Ok(()) => {}
                                            Err(TrySendError::Disconnected(_)) => return,
                                            Err(TrySendError::Full(_)) => {
                                                queue_full_drops += 1;
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        encode_error_warned = false;
                                        encode_skipped_rc += 1;
                                    }
                                    Err(e) => {
                                        encode_errors += 1;
                                        if !encode_error_warned {
                                            tracing::warn!(error = %e, "screen encode failed; dropping the frame");
                                            encode_error_warned = true;
                                        }
                                    }
                                }
                                last_keepalive_at = Some(now_i);
                            }
                        }
                    } else if take_keyframe_request(pli, honour_pli) {
                        // No verified frame exists yet: the PLI is consumed
                        // and there is nothing to send in answer to it.
                        pli_wanted += 1;
                    }
                    tab_lock_drops += 1;
                } else {
                    if tab_lock.is_some() {
                        last_valid_frame = Some(Arc::clone(&frame));
                        pending_seen_at = None;
                    }
                    // A keyframe request is a bit, not a call: read and clear it, so
                    // one PLI produces one IDR and a storm cannot stack them. The
                    // debounce admits at most one PLI-forced IDR per interval; a
                    // request inside the window stays pending (and counts as
                    // suppressed for this frame) instead of being lost, so a
                    // genuine recovery still lands once the window opens.
                    let now = Instant::now();
                    let fresh = take_keyframe_request(pli, honour_pli);
                    if fresh {
                        pli_wanted += 1;
                    }
                    let wanted = fresh || pending_force;
                    let force = if wanted && admit_screen_keyframe(last_forced, now) {
                        last_forced = Some(now);
                        pending_force = false;
                        pli_keyframes += 1;
                        true
                    } else {
                        if fresh {
                            pli_suppressed += 1;
                        }
                        pending_force = wanted;
                        false
                    };
                    // A change in the source's own size forces an IDR on this
                    // frame even when the fitted box is unchanged (a source that
                    // grew or shrank inside the same fitted box): receivers get a fresh reference at the
                    // resolution switch instead of a P-frame chain across it. When
                    // the box did change, the recreated encoder's first encode is
                    // that IDR already and this changes nothing.
                    let force = force || raw_changed;
                    let enc_started = Instant::now();
                    let enc_result = encoder.encode(&frame, force);
                    let enc_ms = enc_started.elapsed();
                    encode_ms_total += enc_ms;
                    encode_calls += 1;
                    encode_ms_last = enc_ms.as_secs_f64() * 1000.0;
                    // Governor: fold this attempt into the ScreenGovernor,
                    // which steps the cadence only on sustained encode cost
                    // past its minimum dwell. Cadence only — the over-budget
                    // guard below still counts its own per-encode streak and
                    // latches the step-down exactly as before, and a governor
                    // change here never resets that streak. The clock is the
                    // loop start (started): monotonic seconds from share start.
                    if let Some(new_fps) =
                        governor.on_encode(encode_ms_last, started.elapsed().as_secs_f64())
                    {
                        interval_secs = governor.interval_secs();
                        interval = Duration::from_secs_f64(interval_secs);
                        tracing::info!(
                            encode_ema_ms = governor.ema_ms.unwrap_or(0.0),
                            fps = new_fps,
                            interval_secs = interval_secs,
                            "screen capture interval governed by encode cost"
                        );
                    }
                    // The over-budget guard counts this encode against the
                    // frame budget (reset by any in-budget encode, in
                    // `next_over_budget_streak`); on the tripping encode from
                    // a box taller than 720p it latches the software ceiling
                    // for the rest of the share — the next frame's desired box
                    // above then recreates at 720p — and logs once. At or
                    // below 720p the guard is a no-op and logs nothing.
                    over_budget_streak =
                        next_over_budget_streak(encode_ms_last, over_budget_streak);
                    if guard_should_step_down(
                        encode_ms_last,
                        over_budget_streak,
                        h,
                        guard_latched_sw,
                    ) {
                        guard_latched_sw = true;
                        tracing::info!("screen encode over budget; stepping down to 720p");
                    }
                    match enc_result {
                        Ok(Some(encoded)) => {
                            encode_error_warned = false;
                            encoded_frames += 1;
                            window_bytes += encoded.bytes.len() as u64;
                            let packet = ScreenPacket {
                                bytes: encoded.bytes,
                                // The access unit's time is when it was captured, not
                                // the index times the intended interval and not the
                                // moment its encode finished.
                                rtp_ms: base_ms + captured.as_millis() as u64,
                                keyframe: encoded.keyframe,
                            };
                            match tx.try_send(ScreenMsg::Packet(packet)) {
                                Ok(()) => {}
                                // The send thread dropped the queue: the share is over,
                                // so this thread ends and releases the capture.
                                Err(TrySendError::Disconnected(_)) => return,
                                // Drop the newest rather than block the capture on a
                                // sender that is behind; the next frame repairs it.
                                Err(TrySendError::Full(_)) => {
                                    queue_full_drops += 1;
                                }
                            }
                        }
                        Ok(None) => {
                            // The rate controller skipped this picture: no access
                            // unit goes on the wire for it.
                            encode_error_warned = false;
                            encode_skipped_rc += 1;
                        }
                        Err(e) => {
                            encode_errors += 1;
                            if !encode_error_warned {
                                tracing::warn!(error = %e, "screen encode failed; dropping the frame");
                                encode_error_warned = true;
                            }
                        }
                    }
                }
                index += 1;
            }
            None => {
                wgc_none += 1;
                // A source that reports itself closed has ended the share: the
                // Media Foundation reader's shape on a lost display. Send the
                // end and stop; the send thread releases the floor. A window
                // share ends for its own reason — the window was closed — and
                // is reported as that rather than as a lost display.
                if !source.is_open() {
                    let _ = tx.send(ScreenMsg::End(closed_end(
                        target,
                        "the screen capture session ended",
                    )));
                    return;
                }
            }
        }
        // Capture health, window-backed shares only, at most twice a second: a
        // minimized or fully covered window keeps delivering its last frame,
        // which would otherwise read as a still picture. The probe is bounded
        // (see `probe_window_capture_health`) and runs only on a transition
        // into a log line and a `CaptureHealth` message; a monitor share is
        // never probed. `TargetClosed` is reported for logging only — the
        // `is_open` flow above already ends such a share.
        if matches!(
            target,
            CaptureTarget::Window { .. } | CaptureTarget::BrowserTab { .. }
        ) && last_health_probe.is_none_or(|at| at.elapsed() >= Duration::from_millis(500))
        {
            last_health_probe = Some(Instant::now());
            let tab_paused_flag = tab_lock
                .as_ref()
                .map(|(shared, _guard)| shared.is_paused())
                .unwrap_or(false);
            let health = probe_capture_health(target.clone(), tab_paused_flag);
            if health != capture_health {
                capture_health = health;
                tracing::info!("screen capture health changed state={:?}", health);
                let _ = tx.try_send(ScreenMsg::CaptureHealth(health));
            }
        }
        // Pace to an absolute deadline. A slow encode or a stalled display that
        // fell a whole frame behind resyncs here rather than emitting a burst of
        // catch-up frames.
        let (deadline, wait) = pace(next, Instant::now(), interval);
        next = deadline;
        // Ten-second telemetry, emitted after the pacing decision and before
        // the sleep so even a quiet (open but frameless) source reports. Every
        // counter in the line is a window counter and resets here; `dropped`
        // is the wire-ward loss in the window — queue-full drops plus
        // rate-control skips — and `kbps_avg` is the window's bytes over its
        // actual elapsed seconds.
        if last_log.elapsed() >= Duration::from_secs(10) {
            let window_secs = last_log.elapsed().as_secs_f64();
            let dropped = queue_full_drops + encode_skipped_rc;
            let kbps_avg = (window_bytes as f64 * 8.0 / (window_secs * 1000.0)) as u64;
            let encode_ms_avg = if encode_calls > 0 {
                encode_ms_total.as_secs_f64() * 1000.0 / encode_calls as f64
            } else {
                0.0
            };
            tracing::info!(
                "screen send wgc_frames={} wgc_none={} encoded_frames={} dropped={} encode_ms_avg={:.2} encode_ms_last={:.2} kbps_avg={} w={} h={} scaled={} recreates={} pli_keyframes={} pli_wanted={} pli_suppressed={} encode_errors={} backend={} tab_lock_drops={}",
                wgc_frames,
                wgc_none,
                encoded_frames,
                dropped,
                encode_ms_avg,
                encode_ms_last,
                kbps_avg,
                w,
                h,
                scaled,
                recreates,
                pli_keyframes,
                pli_wanted,
                pli_suppressed,
                encode_errors,
                encoder.backend(),
                tab_lock_drops
            );
            wgc_frames = 0;
            wgc_none = 0;
            encoded_frames = 0;
            queue_full_drops = 0;
            encode_skipped_rc = 0;
            encode_errors = 0;
            encode_calls = 0;
            encode_ms_total = Duration::ZERO;
            encode_ms_last = 0.0;
            window_bytes = 0;
            scaled = 0;
            recreates = 0;
            pli_wanted = 0;
            pli_suppressed = 0;
            pli_keyframes = 0;
            tab_lock_drops = 0;
            last_log = Instant::now();
        }
        if let Some(wait) = wait {
            thread::sleep(wait);
        }
    }
}

/// Whether a PLI-forced screen keyframe is admitted at `now`: always when
/// none has been forced yet, otherwise only once the media crate's minimum
/// keyframe interval has passed since the last forced one. A request inside
/// the window is not dropped by the caller — it stays pending and is admitted
/// by a later frame — so a PLI storm costs at most one IDR per interval
/// instead of one per frame. Pure arithmetic on instants, beside `pace`, so
/// the window is unit-tested without a clock.
fn admit_screen_keyframe(last_forced: Option<Instant>, now: Instant) -> bool {
    match last_forced {
        None => true,
        Some(last) => now.checked_duration_since(last).is_some_and(|elapsed| {
            elapsed >= openroom_client_media::simulcast::KEYFRAME_MIN_INTERVAL
        }),
    }
}

/// Encode milliseconds above which one encode counts against the frame
/// budget: at the share's 30 fps a frame interval is about 33 ms, and an
/// encode slower than this, plus capture and pacing, cannot hold the rate.
const SCREEN_ENCODE_BUDGET_MS: f64 = 26.0;
/// Consecutive over-budget encodes that trip the step-down guard: thirty
/// at 30 fps is about a second of sustained overload.
const SCREEN_OVER_BUDGET_STREAK: u32 = 30;

/// Whether the streak ending in this encode is over budget: this encode
/// itself was slower than the budget and the consecutive over-budget
/// streak has reached the trip count.
fn over_budget(encode_ms_last: f64, streak: u32) -> bool {
    encode_ms_last > SCREEN_ENCODE_BUDGET_MS && streak >= SCREEN_OVER_BUDGET_STREAK
}

/// The over-budget streak after one encode: incremented by each encode
/// slower than the budget, reset to zero by any in-budget encode.
fn next_over_budget_streak(encode_ms_last: f64, streak: u32) -> u32 {
    if encode_ms_last > SCREEN_ENCODE_BUDGET_MS {
        streak.saturating_add(1)
    } else {
        0
    }
}

/// Whether the over-budget guard should latch its step-down after this
/// encode: only on the tripping encode (never once latched, so the
/// caller's single INFO line fires once), and only from a box taller than
/// the 720p software ceiling — at or below it there is nothing to step
/// down to, and the guard is a no-op.
fn guard_should_step_down(
    encode_ms_last: f64,
    streak: u32,
    current_height: u32,
    already_latched: bool,
) -> bool {
    !already_latched && current_height > SCREEN_HEIGHT && over_budget(encode_ms_last, streak)
}

/// Where the pacer stands after one iteration: the deadline the next iteration
/// paces from, and how long to wait for it.
///
/// Pure arithmetic on instants, so the deadline, the wait and the resync are
/// unit-tested without a clock or a sleeping thread. A loop that fell more than
/// a whole interval behind (a slow encode, a stalled display) resyncs to `now`
/// instead of emitting a burst of catch-up frames; a loop a little behind, or
/// exactly on time, ticks at once without stretching the next frame.
fn pace(next: Instant, now: Instant, interval: Duration) -> (Instant, Option<Duration>) {
    let target = next + interval;
    if target > now {
        (target, Some(target - now))
    } else if now.duration_since(target) > interval {
        (now, None)
    } else {
        (target, None)
    }
}

/// How often the paused tab-lock re-encodes the last verified frame so
/// receivers keep a live picture instead of a frozen one.
const TAB_LOCK_KEEPALIVE: Duration = Duration::from_millis(850);

/// EMA weight for one encode-cost sample in the capture governor below.
const GOVERNOR_ALPHA: f64 = 0.15;
/// Encode attempts excluded from the governor EMA at stream start (and
/// after an encoder rebuild): the first encodes of a fresh encoder are
/// IDRs whose cost says nothing about the steady state, and the EMA is
/// seeded by the first sample after them instead.
const WARMUP_FRAMES: u32 = 3;
/// Minimum seconds between two governor cadence changes. The sustained
/// timers below keep counting while this dwell runs, so a genuine
/// overload demotes the moment the dwell expires rather than a full
/// sustained window after it.
const MIN_DWELL_SECS: f64 = 2.5;
/// Seconds the EMA must stay strictly above its down threshold before
/// the governor steps down one rung (30 to 20 fps, or 20 to 15 fps).
const GOVERNOR_DOWN_SUSTAINED_SECS: f64 = 1.5;
/// Seconds the EMA must stay strictly below its up threshold before the
/// governor steps up one rung (15 to 20 fps, or 20 to 30 fps).
const GOVERNOR_UP_SUSTAINED_SECS: f64 = 3.0;
/// An EMA above this at 30 fps wants the 20 fps rung.
const GOVERNOR_30_TO_20_EMA_MS: f64 = 27.0;
/// An EMA above this at 20 fps wants the 15 fps rung.
const GOVERNOR_20_TO_15_EMA_MS: f64 = 42.0;
/// An EMA below this at 15 fps wants the 20 fps rung.
const GOVERNOR_15_TO_20_EMA_MS: f64 = 30.0;
/// An EMA below this at 20 fps wants the 30 fps rung.
const GOVERNOR_20_TO_30_EMA_MS: f64 = 19.0;
/// The largest single-frame cost, in ms, the governor EMA ever sees: an
/// IDR spike is clamped to this before blending, so one slow frame cannot
/// whipsaw the cadence on its own.
const GOVERNOR_MAX_COST_MS: f64 = 50.0;

/// The capture cadence governor: a pure, time-driven state machine over
/// one rung at a time (30, 20 or 15 fps), fed encode costs and a monotonic
/// share clock by the send loop and unit-tested without a clock or a
/// share. It sits beside pace, which consumes the interval it selects.
///
/// One encode is folded in per on_encode call. The first WARMUP_FRAMES
/// samples are excluded entirely — the EMA stays None through warm-up and
/// is seeded by the first sample after it — so a fresh encoder's IDR
/// costs never demote the cadence. Every later sample is clamped to
/// GOVERNOR_MAX_COST_MS and blended into the EMA with GOVERNOR_ALPHA,
/// seeding the EMA with the clamped cost when it is still None. A sample
/// whose cost is non-finite or negative is ignored entirely: no EMA
/// update, no warm-up step and no timer change.
///
/// Transitions are then evaluated from the current rung and the EMA: at
/// 30 fps an EMA above GOVERNOR_30_TO_20_EMA_MS sustained for
/// GOVERNOR_DOWN_SUSTAINED_SECS steps down to 20; at 20 fps an EMA above
/// GOVERNOR_20_TO_15_EMA_MS sustained as long steps down to 15; at 15 fps
/// an EMA below GOVERNOR_15_TO_20_EMA_MS sustained for
/// GOVERNOR_UP_SUSTAINED_SECS steps up to 20; at 20 fps an EMA below
/// GOVERNOR_20_TO_30_EMA_MS sustained as long steps up to 30. The
/// over_since and under_since stamps record when the current rung's
/// condition first became true and clear the moment it is false, so the
/// sustained window is continuous. A change fires only when its sustained
/// window has elapsed and at least MIN_DWELL_SECS has passed since the
/// previous change, and it moves exactly one rung, stamps the change and
/// clears both timers; the timers keep counting during the dwell, so a
/// sustained overload that is already ripe when the dwell expires demotes
/// at once instead of waiting out a fresh window. last_change_secs starts
/// one dwell before the share clock (which starts at zero), so the first
/// change is governed by its sustained window alone.
///
/// This governs cadence only. The over-budget guard is independent: it
/// still counts consecutive encodes slower than its own 26 ms budget
/// (next_over_budget_streak) and latches the 720p box step-down
/// (guard_should_step_down) on that streak, so a slower cadence neither
/// resets the streak nor stands the guard down — at 15 fps thirty
/// over-budget encodes simply take longer in wall time to accumulate.
/// A governor change therefore never touches the guard streak.
struct ScreenGovernor {
    ema_ms: Option<f64>,
    fps: u32,
    warmup_left: u32,
    last_change_secs: f64,
    over_since: Option<f64>,
    under_since: Option<f64>,
}

impl ScreenGovernor {
    fn new() -> Self {
        Self {
            ema_ms: None,
            fps: SCREEN_FPS,
            warmup_left: WARMUP_FRAMES,
            last_change_secs: -MIN_DWELL_SECS,
            over_since: None,
            under_since: None,
        }
    }

    /// Back to fresh: top rung, warm-up re-armed and both sustained
    /// timers cleared. The send loop calls this where it rebuilds the
    /// encoder (resize or policy flip), so the new encoder's costs are
    /// re-learned instead of inheriting the old box's estimate.
    fn reset(&mut self) {
        *self = Self::new();
    }

    /// The capture interval this rung paces at, in seconds.
    fn interval_secs(&self) -> f64 {
        1.0 / f64::from(self.fps)
    }

    /// Fold one encode attempt into the governor at share-clock
    /// now_secs, returning the new cadence when this sample completes a
    /// transition (see the type doc) and None otherwise.
    fn on_encode(&mut self, cost_ms: f64, now_secs: f64) -> Option<u32> {
        if !cost_ms.is_finite() || cost_ms < 0.0 || !now_secs.is_finite() {
            return None;
        }
        if self.warmup_left > 0 {
            self.warmup_left -= 1;
            return None;
        }
        let clamped = cost_ms.min(GOVERNOR_MAX_COST_MS);
        let ema = match self.ema_ms {
            Some(ema) => ema + GOVERNOR_ALPHA * (clamped - ema),
            None => clamped,
        };
        self.ema_ms = Some(ema);
        let (over, under) = match self.fps {
            30 => (ema > GOVERNOR_30_TO_20_EMA_MS, false),
            20 => (
                ema > GOVERNOR_20_TO_15_EMA_MS,
                ema < GOVERNOR_20_TO_30_EMA_MS,
            ),
            15 => (false, ema < GOVERNOR_15_TO_20_EMA_MS),
            _ => (false, false),
        };
        if over {
            if self.over_since.is_none() {
                self.over_since = Some(now_secs);
            }
        } else {
            self.over_since = None;
        }
        if under {
            if self.under_since.is_none() {
                self.under_since = Some(now_secs);
            }
        } else {
            self.under_since = None;
        }
        let dwell_done = now_secs - self.last_change_secs >= MIN_DWELL_SECS;
        if !dwell_done {
            return None;
        }
        let sustained_over = over
            && self
                .over_since
                .is_some_and(|since| now_secs - since >= GOVERNOR_DOWN_SUSTAINED_SECS);
        let sustained_under = under
            && self
                .under_since
                .is_some_and(|since| now_secs - since >= GOVERNOR_UP_SUSTAINED_SECS);
        let next = if sustained_over {
            match self.fps {
                30 => Some(20),
                20 => Some(15),
                _ => None,
            }
        } else if sustained_under {
            match self.fps {
                15 => Some(20),
                20 => Some(30),
                _ => None,
            }
        } else {
            None
        };
        let next = next?;
        self.fps = next;
        self.last_change_secs = now_secs;
        self.over_since = None;
        self.under_since = None;
        Some(next)
    }
}

/// The room's presenter slot, as the runtime uses it. Behind a trait so the
/// state machine is testable without a server: the product ties it to the typed
/// HTTP client, a test counts the calls.
pub trait Floor {
    /// Claim the single presenter slot. Err is the server's sentence: someone
    /// else is presenting (409), or the policy forbids this participant (403).
    fn claim(&self) -> Result<(), String>;
    /// Give the slot back. Best-effort at teardown.
    fn release(&self) -> Result<(), String>;
}

/// What the share state machine reports to the meeting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareNotice {
    /// The floor is held and frames are flowing.
    Started,
    /// The share ended by request.
    Stopped,
    /// A live window share ended because its window was closed. Not a user's
    /// stop and not a failure, so it has its own notice and its own sentence.
    TargetClosed,
    /// A live browser-tab share ended because its tab was closed. Not a
    /// user's stop and not a failure, so it has its own notice and sentence.
    TabClosed,
    /// The shared tab stopped showing: the share stays up, paused, until
    /// the user returns to the tab.
    TabPaused,
    /// The shared tab is showing again after a pause: live frames resume.
    TabResumed,
    /// The share could not start, or died mid-share. The sentence is for the
    /// user.
    Failed(String),
}

enum Phase {
    Idle,
    /// The claim is in flight on the floor thread. Nothing is captured yet,
    /// so a refusal leaves the room as it was.
    Claiming,
    Sharing,
}

/// One call into the [`Floor`], queued in the order the state machine made
/// it.
///
/// A claim is an HTTP round trip, and the thread that may not wait for one is
/// the send thread: it also pumps audio at a 1 ms tick in MMCSS's "Pro Audio"
/// class, so a slow or hung control plane would stall the microphone. The
/// queue is one thread, so a release can never overtake the claim it gives
/// back — including a cancellation, which is queued behind the claim and so
/// reaches the server only after the grant it undoes.
enum FloorCmd {
    Claim(SyncSender<Result<(), String>>),
    /// The user stopped, or the runtime is being torn down, while a claim was
    /// in flight. Queued behind the claim so it is evaluated against that
    /// claim's real outcome: it gives back a grant, and only a grant.
    CancelClaim,
    Release,
}

fn floor_worker<F: Floor>(floor: Arc<F>, commands: Receiver<FloorCmd>) {
    // Whether this runtime currently holds the slot, so a release is only
    // ever sent for a grant that actually happened (a stale release must not
    // stop whoever really holds it). The one thread sees both the claim's
    // outcome and every release, so it keeps them in order without a lock.
    let mut held = false;
    for command in commands {
        match command {
            FloorCmd::Claim(reply) => match floor.claim() {
                Ok(()) => {
                    held = true;
                    let _ = reply.send(Ok(()));
                }
                Err(e) => {
                    held = false;
                    let _ = reply.send(Err(e));
                }
            },
            // The claim ahead of this command has already run, so `held` is
            // its real outcome. A cancelled start hands its grant straight
            // back here, which is what lets a teardown that never polls again
            // still release the slot.
            FloorCmd::CancelClaim => {
                if held {
                    let _ = floor.release();
                    held = false;
                }
            }
            FloorCmd::Release => {
                if held {
                    let _ = floor.release();
                    held = false;
                }
            }
        }
    }
}

/// The notice a capture-health transition owes the dock for the tab-lock,
/// given the paused state already reported. Only the two edges speak:
/// entering PausedWrongTab pauses, and returning to Active (from paused)
/// resumes; every other health, and a repeated edge, is silent. Pure, so
/// the edge table is unit-tested without a runtime.
fn tab_pause_notice(prev_paused: bool, health: CaptureHealth) -> Option<(bool, ShareNotice)> {
    match (prev_paused, health) {
        (false, CaptureHealth::PausedWrongTab) => Some((true, ShareNotice::TabPaused)),
        (true, CaptureHealth::Active) => Some((false, ShareNotice::TabResumed)),
        _ => None,
    }
}
/// The screen-share state machine and the encode thread it owns.
///
/// One instance lives on the send thread. It is the single owner of the share:
/// the floor claim, the capture, the encoder and the frame flow all move
/// together, so "sharing" is never a claim with nothing behind it, and a fault
/// never leaves the slot held.
pub struct ScreenRuntime<F: Floor> {
    /// The floor itself, kept for the tests that read its counters; the
    /// production path reaches it through the queue thread's own handle.
    #[cfg(test)]
    floor: Arc<F>,
    /// Ties the runtime to its floor type. The production build has no field
    /// that names `F` (the floor lives on its own thread), so without this the
    /// type parameter would be unused outside tests.
    _floor: std::marker::PhantomData<fn() -> F>,
    /// Every claim and release, in order, to the one thread that performs
    /// them. See [`FloorCmd`].
    floor_tx: mpsc::Sender<FloorCmd>,
    /// The answer to the claim in flight, if any. Polled by [`poll`](Self::poll),
    /// never waited on.
    claim: Option<Receiver<Result<(), String>>>,
    pli: Arc<AtomicU64>,
    honour_pli: bool,
    /// Whether this meeting offers a screen m-line at all. False means the
    /// publisher never offered one, so a start is refused rather than sending
    /// frames into no track.
    allow: bool,
    open: OpenSource,
    /// The local Stage's preview slot. The capture thread writes the frame it
    /// encodes; this runtime clears it on every return to Idle, so a stopped
    /// share never leaves a picture behind for the Stage to draw.
    preview: PreviewSlot,
    /// The display the next share captures, chosen by the UI and handed to
    /// `open` when the grant arrives.
    pending: CaptureTarget,
    /// When this runtime was built, on the meeting's own monotonic clock. Each
    /// share's media clock starts here plus the time since, so a restart never
    /// rewinds the m-line's RTP timestamps.
    started: Instant,
    phase: Phase,
    send: Option<ScreenSend>,
    rx: Option<Receiver<ScreenMsg>>,
    published: u64,
    /// Whether the tab-lock currently holds this share paused (the dock was
    /// told, and has not yet been told it resumed).
    tab_paused: bool,
    /// The screen encoder's hardware policy, shared with the settings
    /// screen through the media handle. Test builds pass a Software atomic
    /// (see build_screen_encoder), so the runtime tests never depend on
    /// the host GPU driver.
    hw_policy: HwPolicyAtomic,
}

impl<F: Floor + Send + Sync + 'static> ScreenRuntime<F> {
    pub fn new(
        floor: F,
        pli: Arc<AtomicU64>,
        honour_pli: bool,
        allow: bool,
        open: OpenSource,
        preview: PreviewSlot,
        hw_policy: HwPolicyAtomic,
    ) -> Self {
        let floor = Arc::new(floor);
        #[cfg(test)]
        let test_floor = Arc::clone(&floor);
        let (floor_tx, floor_rx) = mpsc::channel();
        // A failed spawn leaves no reader: every send then fails and a claim
        // is reported as unavailable, rather than panicking here where there
        // is no caller to tell.
        let _ = thread::Builder::new()
            .name("zr-screen-floor".into())
            .spawn(move || floor_worker(floor, floor_rx));
        Self {
            #[cfg(test)]
            floor: test_floor,
            _floor: std::marker::PhantomData,
            floor_tx,
            claim: None,
            pli,
            honour_pli,
            allow,
            open,
            preview,
            pending: CaptureTarget::Primary,
            started: Instant::now(),
            phase: Phase::Idle,
            send: None,
            rx: None,
            published: 0,
            tab_paused: false,
            hw_policy,
        }
    }

    /// Whether a share is currently held. The send loop reads this to gate the
    /// system-audio capture: it runs only while a share is actually up, not
    /// while a claim is still in flight.
    pub fn is_sharing(&self) -> bool {
        matches!(self.phase, Phase::Sharing)
    }

    /// Whether a claim is still in flight. Tests pump [`poll`](Self::poll)
    /// until this is false, which is what the send loop does on its ticks.
    #[cfg(test)]
    pub fn is_claiming(&self) -> bool {
        matches!(self.phase, Phase::Claiming)
    }

    /// Encoded screen access units handed to the wire so far.
    #[cfg(test)]
    pub fn published(&self) -> u64 {
        self.published
    }

    /// Ask for the floor and start capturing `target` once it is granted. The
    /// claim runs on the floor thread and [`poll`](Self::poll) opens the capture
    /// when the answer arrives, so a claim cannot lengthen a send tick. The floor
    /// is released when the capture will not open, so a start that fails leaves
    /// the room exactly as it was.
    pub fn start(&mut self, target: CaptureTarget, notify: &mut dyn FnMut(ShareNotice)) {
        if !self.allow {
            notify(ShareNotice::Failed(
                "this meeting was not started with a screen source (set OPENROOM_SCREEN)"
                    .to_string(),
            ));
            return;
        }
        if !matches!(self.phase, Phase::Idle) {
            return;
        }
        // A fresh claim must not draw the last share's picture while it waits:
        // the slot is cleared here as well as on the way out.
        self.clear_preview();
        self.pending = target;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self.floor_tx.send(FloorCmd::Claim(reply_tx)).is_err() {
            notify(ShareNotice::Failed(
                "the share controller is not running".to_string(),
            ));
            return;
        }
        self.claim = Some(reply_rx);
        self.phase = Phase::Claiming;
        tracing::info!("screen share claim sent");
    }

    /// Take the claim's answer, if it has arrived, and open the capture on a
    /// grant. Called from the send loop; never blocks.
    pub fn poll(&mut self, notify: &mut dyn FnMut(ShareNotice)) {
        if !matches!(self.phase, Phase::Claiming) {
            return;
        }
        let result = match self.claim.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Empty)) | None => return,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err("the share controller stopped before it answered".to_string())
            }
        };
        self.claim = None;
        match result {
            Ok(()) => self.open_capture(notify),
            Err(e) => {
                self.phase = Phase::Idle;
                // Belt and braces: a refused claim is another way back to Idle,
                // and no picture should survive one.
                self.clear_preview();
                notify(ShareNotice::Failed(e));
            }
        }
    }

    /// Open the source and the encoder once the floor is held. The source is
    /// opened inside the capture thread, so neither this call nor a send tick
    /// waits for the display.
    fn open_capture(&mut self, notify: &mut dyn FnMut(ShareNotice)) {
        let (tx, rx) = mpsc::sync_channel::<ScreenMsg>(SCREEN_QUEUE_CAP);
        let setup = ScreenSetup {
            open: Arc::clone(&self.open),
            target: self.pending.clone(),
            pli: Arc::clone(&self.pli),
            honour_pli: self.honour_pli,
            base_ms: self.started.elapsed().as_millis() as u64,
            tx,
            preview: Arc::clone(&self.preview),
            hw_policy: Arc::clone(&self.hw_policy),
            // Seeded once per share, beside the policy clone it travels
            // with: mid-share changes to OPENROOM_SCREEN_MAX_HEIGHT do not
            // resize a running share.
            env_max_height: screen_max_height_from_env(),
        };
        match ScreenSend::start(setup) {
            Ok(send) => {
                self.send = Some(send);
                self.rx = Some(rx);
                self.phase = Phase::Sharing;
                tracing::info!("screen share started");
                notify(ShareNotice::Started);
            }
            Err(e) => {
                self.phase = Phase::Idle;
                self.clear_preview();
                let _ = self.floor_tx.send(FloorCmd::Release);
                notify(ShareNotice::Failed(e));
            }
        }
    }

    /// Forget the local preview. Called on every transition back to Idle, so a
    /// frame the capture thread wrote can never be drawn over a share that has
    /// ended; a poisoned lock is ignored because there is nothing to do but
    /// leave it empty.
    fn clear_preview(&self) {
        if let Ok(mut slot) = self.preview.lock() {
            *slot = None;
        }
    }

    /// End the share: stop the capture and encoder, then give the floor back.
    pub fn stop(&mut self, notify: &mut dyn FnMut(ShareNotice)) {
        match self.phase {
            Phase::Sharing => {
                // Release the queue first, then drop the handle: joining the
                // thread releases the capture and the encoder before the floor
                // is given back.
                self.rx = None;
                self.send = None;
                self.phase = Phase::Idle;
                // The capture thread is joined (its handle dropped above), so no
                // further frame can be written; clearing now cannot race it.
                self.clear_preview();
                // Queued, not waited on: the send thread keeps its tick, and
                // the release still lands after anything ahead of it.
                let _ = self.floor_tx.send(FloorCmd::Release);
                self.tab_paused = false;
                tracing::info!("screen share stopped");
                notify(ShareNotice::Stopped);
            }
            Phase::Claiming => {
                // The claim is still in flight. Hand its cancellation to the
                // floor thread, queued behind the claim itself: the thread
                // gives the grant back iff it lands, so a teardown that never
                // polls again still cannot leave the slot held.
                self.phase = Phase::Idle;
                self.claim = None;
                self.clear_preview();
                let _ = self.floor_tx.send(FloorCmd::CancelClaim);
                tracing::info!("screen share stopped while the claim was in flight");
                notify(ShareNotice::Stopped);
            }
            Phase::Idle => {}
        }
    }

    /// Write whatever the screen thread produced, bounded to one queue's worth
    /// so the pass cannot be lengthened by a share burst. A mid-share end
    /// releases the floor and reports the loss.
    pub fn drain<S: PacketSink + ?Sized>(
        &mut self,
        session: &mut S,
        notify: &mut dyn FnMut(ShareNotice),
    ) {
        if !matches!(self.phase, Phase::Sharing) {
            return;
        }
        for _ in 0..SCREEN_QUEUE_CAP {
            let msg = self.rx.as_ref().and_then(|rx| rx.try_recv().ok());
            match msg {
                Some(ScreenMsg::Packet(packet)) => {
                    if session.write_screen(&packet) {
                        self.published += 1;
                    }
                }
                Some(ScreenMsg::CaptureHealth(health)) => {
                    // A health transition, not a frame. Only the tab-lock
                    // edges become notices (paused, then resumed); every
                    // other health is logged by the capture thread and the
                    // UI keeps no copy, so there is nothing else to do.
                    if let Some((paused, notice)) = tab_pause_notice(self.tab_paused, health) {
                        self.tab_paused = paused;
                        notify(notice);
                    }
                }
                Some(ScreenMsg::End(ScreenEnd::Lost(reason))) => {
                    // A capture that died mid-share is not a user's stop: drop
                    // the source, give the floor back, and say why.
                    self.rx = None;
                    self.send = None;
                    self.phase = Phase::Idle;
                    self.clear_preview();
                    let _ = self.floor_tx.send(FloorCmd::Release);
                    tracing::warn!(error = %reason, "screen share lost mid-share");
                    self.tab_paused = false;
                    notify(ShareNotice::Failed(reason));
                    break;
                }
                Some(ScreenMsg::End(ScreenEnd::TargetClosed)) => {
                    // The same teardown as a lost capture, but a window closing
                    // is neither a user's stop nor a failure: report it as its
                    // own end so the dock names the cause without an error.
                    self.rx = None;
                    self.send = None;
                    self.phase = Phase::Idle;
                    self.clear_preview();
                    let _ = self.floor_tx.send(FloorCmd::Release);
                    tracing::info!("screen share ended: the shared window closed");
                    self.tab_paused = false;
                    notify(ShareNotice::TargetClosed);
                    break;
                }
                Some(ScreenMsg::End(ScreenEnd::TabClosed)) => {
                    // The same teardown as a closed window, but the tab the
                    // share was locked to was closed: report it as its own
                    // end so the dock names the tab without an error.
                    self.rx = None;
                    self.send = None;
                    self.phase = Phase::Idle;
                    self.clear_preview();
                    let _ = self.floor_tx.send(FloorCmd::Release);
                    tracing::info!("screen share ended: the shared tab was closed");
                    self.tab_paused = false;
                    notify(ShareNotice::TabClosed);
                    break;
                }
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn a_meeting_opens_a_screen_only_where_the_build_can_capture() {
        // An explicit `OPENROOM_SCREEN` always offers a source, whatever the build.
        assert!(
            open_source(true).is_some(),
            "an explicit OPENROOM_SCREEN must offer a source"
        );
        // Unset: the real display on a `screen-wgc` or `screen-portal` build and
        // nothing elsewhere, so a build that cannot capture draws the control
        // disabled instead of offering a picture it cannot produce.
        assert_eq!(
            open_source(false).is_some(),
            openroom_client_media::screen_source::SCREEN_WGC
                || openroom_client_media::screen_source::SCREEN_PORTAL,
            "an unset OPENROOM_SCREEN must open a source exactly when the build can capture"
        );
    }

    /// A floor that records its calls and can refuse a claim, so the state
    /// machine is tested without a server.
    struct FakeFloor {
        refuse: Option<String>,
        claims: AtomicUsize,
        releases: AtomicUsize,
    }

    impl FakeFloor {
        fn new() -> Self {
            Self {
                refuse: None,
                claims: AtomicUsize::new(0),
                releases: AtomicUsize::new(0),
            }
        }

        fn refusing(reason: &str) -> Self {
            Self {
                refuse: Some(reason.to_string()),
                claims: AtomicUsize::new(0),
                releases: AtomicUsize::new(0),
            }
        }
    }

    impl Floor for FakeFloor {
        fn claim(&self) -> Result<(), String> {
            self.claims.fetch_add(1, Ordering::SeqCst);
            match &self.refuse {
                Some(reason) => Err(reason.clone()),
                None => Ok(()),
            }
        }

        fn release(&self) -> Result<(), String> {
            self.releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// A floor whose claim takes real time, so a test can observe the window
    /// the state machine spends waiting for it.
    struct SlowFloor {
        delay: Duration,
        refuse: Option<String>,
        claims: AtomicUsize,
        releases: AtomicUsize,
    }

    impl SlowFloor {
        fn new(delay: Duration) -> Self {
            Self {
                delay,
                refuse: None,
                claims: AtomicUsize::new(0),
                releases: AtomicUsize::new(0),
            }
        }

        fn refusing(delay: Duration, reason: &str) -> Self {
            Self {
                delay,
                refuse: Some(reason.to_string()),
                claims: AtomicUsize::new(0),
                releases: AtomicUsize::new(0),
            }
        }
    }

    impl Floor for SlowFloor {
        fn claim(&self) -> Result<(), String> {
            self.claims.fetch_add(1, Ordering::SeqCst);
            thread::sleep(self.delay);
            match &self.refuse {
                Some(reason) => Err(reason.clone()),
                None => Ok(()),
            }
        }

        fn release(&self) -> Result<(), String> {
            self.releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// A sink that counts screen access units.
    #[derive(Default)]
    struct CountingSink {
        written: usize,
        keyframes: usize,
    }

    impl PacketSink for CountingSink {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            false
        }

        fn write_screen(&mut self, packet: &ScreenPacket) -> bool {
            self.written += 1;
            if packet.keyframe {
                self.keyframes += 1;
            }
            true
        }
    }

    /// A fresh, empty preview slot, the shape the media thread hands a runtime.
    fn preview() -> PreviewSlot {
        Arc::new(Mutex::new(None))
    }

    /// A factory whose source is born closed: the state the post-open
    /// `is_open` check reads, when the target dies in the instant between
    /// `open` and the first pull.
    fn open_failure() -> OpenSource {
        Arc::new(|_target: CaptureTarget| {
            Ok(ScreenSource::Fault(
                openroom_client_media::screen_source::FaultScreen::open_failure(),
            ))
        })
    }

    /// A factory over the fault double, so the share's frames and its death are
    /// deterministic (the fault double counts pulls, not the clock).
    fn fault(after: u32) -> OpenSource {
        Arc::new(move |_target: CaptureTarget| {
            Ok(ScreenSource::Fault(
                openroom_client_media::screen_source::FaultScreen::mid_share(after),
            ))
        })
    }

    /// A factory over the deterministic animated source.
    fn synthetic() -> OpenSource {
        Arc::new(|_target: CaptureTarget| {
            Ok(ScreenSource::Synthetic(
                openroom_client_media::synthetic::SyntheticSource::new(
                    SCREEN_WIDTH,
                    SCREEN_HEIGHT,
                    30,
                    1,
                ),
            ))
        })
    }

    /// Pump `poll` until an in-flight claim has been answered, so a test sees
    /// the state the send loop reaches on its ticks. The claim itself runs on
    /// the floor thread; nothing here waits for HTTP on the caller.
    fn settle<F: Floor + Send + Sync + 'static>(
        runtime: &mut ScreenRuntime<F>,
        notices: &mut Vec<ShareNotice>,
    ) {
        let until = Instant::now() + Duration::from_secs(2);
        while runtime.is_claiming() && Instant::now() < until {
            runtime.poll(&mut |n| notices.push(n));
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait until the capture factory has been called `want` times.
    ///
    /// `ScreenSend::start` spawns the thread and returns, and the thread calls
    /// `open` on it, so an assertion straight after a start races that spawn.
    /// This waits for the factory's own record rather than for a wall clock.
    fn wait_for_opens(seen: &Mutex<Vec<CaptureTarget>>, want: usize) {
        let until = Instant::now() + Duration::from_secs(2);
        while seen
            .lock()
            .expect("the open recorder is not poisoned")
            .len()
            < want
            && Instant::now() < until
        {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Ask for a share and pump until the claim is answered.
    fn start_now<F: Floor + Send + Sync + 'static>(
        runtime: &mut ScreenRuntime<F>,
        notices: &mut Vec<ShareNotice>,
    ) {
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        settle(runtime, notices);
    }

    /// A release is queued to the floor thread, so its counter lands a moment
    /// after `stop` returns.
    fn wait_count(count: &AtomicUsize, want: usize) {
        let until = Instant::now() + Duration::from_secs(2);
        while count.load(Ordering::SeqCst) < want && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Drain until the runtime stops sharing or the deadline passes, collecting
    /// every notice. The screen thread runs in real time, so the test waits for
    /// it rather than asserting on a single pump.
    fn drain_until_done<F: Floor + Send + Sync + 'static>(
        runtime: &mut ScreenRuntime<F>,
        sink: &mut CountingSink,
    ) -> Vec<ShareNotice> {
        let notices = Arc::new(Mutex::new(Vec::new()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime.is_sharing() && Instant::now() < deadline {
            let seen = Arc::clone(&notices);
            runtime.drain(sink, &mut |n| seen.lock().unwrap().push(n));
            thread::sleep(Duration::from_millis(5));
        }
        let seen = Arc::clone(&notices);
        runtime.drain(sink, &mut |n| seen.lock().unwrap().push(n));
        notices.lock().unwrap().clone()
    }

    #[test]
    fn a_refused_floor_starts_no_encoder_and_releases_nothing() {
        let floor = FakeFloor::refusing("the room refused the share: conflict");
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut notices = Vec::new();
        start_now(&mut runtime, &mut notices);
        assert_eq!(
            notices,
            vec![ShareNotice::Failed(
                "the room refused the share: conflict".to_string()
            )]
        );
        assert!(!runtime.is_sharing(), "a refused claim left the share up");
        // The claim was made, but nothing opened, so the slot was never held
        // and must not be released: releasing a slot never claimed would stop
        // whoever actually holds it.
        assert_eq!(runtime.floor.claims.load(Ordering::SeqCst), 1);
        assert_eq!(runtime.floor.releases.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_screen_missing_its_m_line_is_refused() {
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            false,
            synthetic(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut notices = Vec::new();
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        assert!(matches!(notices.as_slice(), [ShareNotice::Failed(_)]));
        assert_eq!(
            runtime.floor.claims.load(Ordering::SeqCst),
            0,
            "a start without a screen m-line claimed the floor"
        );
    }

    #[test]
    fn a_mid_share_loss_releases_the_floor_and_reports_it() {
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            fault(2),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut ignored = Vec::new();
        start_now(&mut runtime, &mut ignored);
        assert!(
            runtime.is_sharing(),
            "the claim was granted but no share ran"
        );
        let mut sink = CountingSink::default();
        // The loss is reported through `drain`, so it is the drained notices
        // that must carry it - not the start's own `Started`.
        let notices = drain_until_done(&mut runtime, &mut sink);
        assert!(!runtime.is_sharing(), "a dead capture left the share up");
        wait_count(&runtime.floor.releases, 1);
        assert_eq!(
            runtime.floor.releases.load(Ordering::SeqCst),
            1,
            "a mid-share loss did not give the floor back"
        );
        assert!(
            notices.iter().any(|n| matches!(n, ShareNotice::Failed(_))),
            "the loss was not reported: {notices:?}"
        );
        // The negative control for the frame flow: frames the double
        // promised were published before the death. At least one must land;
        // an AU can still be in flight on the worker thread when the source
        // closes, so the second one may not land.
        assert!(
            sink.written >= 1,
            "the fault double published {written} frames",
            written = sink.written
        );
    }

    #[test]
    fn a_closed_window_share_ends_as_target_closed_and_releases_the_floor() {
        // A window share whose source reports itself closed is the window
        // closing, not a lost display. The runtime must tear it down exactly as
        // it does a lost capture — release the floor, clear the preview — but
        // report `TargetClosed` instead of a `Failed` sentence, so the dock can
        // name the cause rather than paint an error.
        let slot = preview();
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            fault(2),
            Arc::clone(&slot),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut ignored = Vec::new();
        // The window target is what makes the end a closure rather than a loss.
        runtime.start(
            CaptureTarget::Window {
                hwnd: 42,
                process_name: String::new(),
                class_name: String::new(),
                minimized: false,
                width: 0,
                height: 0,
            },
            &mut |n| ignored.push(n),
        );
        settle(&mut runtime, &mut ignored);
        assert!(
            runtime.is_sharing(),
            "the claim was granted but no share ran"
        );
        let mut sink = CountingSink::default();
        // The end is reported through `drain`, so the drained notices are what
        // must carry it — not the start's own `Started`.
        let notices = drain_until_done(&mut runtime, &mut sink);
        assert!(!runtime.is_sharing(), "a closed window left the share up");
        wait_count(&runtime.floor.releases, 1);
        assert_eq!(
            runtime.floor.releases.load(Ordering::SeqCst),
            1,
            "a closed window did not give the floor back"
        );
        assert!(
            notices.contains(&ShareNotice::TargetClosed),
            "a closed window was not reported as TargetClosed: {notices:?}"
        );
        assert!(
            !notices.iter().any(|n| matches!(n, ShareNotice::Failed(_))),
            "a closed window was reported as a failure: {notices:?}"
        );
        assert!(
            slot.lock().unwrap().is_none(),
            "a closed window's preview was left behind"
        );
    }

    #[test]
    fn a_tab_closed_end_tears_down_as_tab_closed_not_a_failure() {
        // The TabClosed twin of the closed-window drain, driven straight
        // into the queue the capture thread would write to: no source needs
        // to close for the drain arm to be pinned.
        let mut runtime = ScreenRuntime::new(
            FakeFloor::new(),
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            fault(2),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let (tx, rx) = std::sync::mpsc::sync_channel(SCREEN_QUEUE_CAP);
        tx.send(ScreenMsg::End(ScreenEnd::TabClosed)).unwrap();
        runtime.rx = Some(rx);
        runtime.phase = Phase::Sharing;
        runtime.tab_paused = true;
        let mut sink = CountingSink::default();
        let mut notices = Vec::new();
        runtime.drain(&mut sink, &mut |n| notices.push(n));
        assert!(!runtime.is_sharing(), "a closed tab left the share up");
        assert!(!runtime.tab_paused, "a closed tab left the pause latched");
        assert_eq!(notices, vec![ShareNotice::TabClosed]);
    }
    #[test]
    fn a_window_closed_as_it_opens_ends_target_closed_not_a_failure() {
        // The same window closure, one instant earlier: the source is closed
        // the moment it opens, before any frame. The post-open `is_open` check
        // must reach the same neutral end as the mid-share one, so a target
        // destroyed in that window is not painted as a start failure.
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            open_failure(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut ignored = Vec::new();
        runtime.start(
            CaptureTarget::Window {
                hwnd: 7,
                process_name: String::new(),
                class_name: String::new(),
                minimized: false,
                width: 0,
                height: 0,
            },
            &mut |n| ignored.push(n),
        );
        settle(&mut runtime, &mut ignored);
        let mut sink = CountingSink::default();
        let notices = drain_until_done(&mut runtime, &mut sink);
        assert!(notices.contains(&ShareNotice::TargetClosed), "{notices:?}");
        assert!(
            !notices.iter().any(|n| matches!(n, ShareNotice::Failed(_))),
            "a window closed as it opened was painted as a failure: {notices:?}"
        );
    }

    #[test]
    fn a_display_that_never_opened_is_still_a_failure() {
        // The other arm of `closed_end`: a display that is closed on arrival is
        // a real open failure with a sentence, not a silent `TargetClosed`.
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            open_failure(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut ignored = Vec::new();
        runtime.start(CaptureTarget::Primary, &mut |n| ignored.push(n));
        settle(&mut runtime, &mut ignored);
        let mut sink = CountingSink::default();
        let notices = drain_until_done(&mut runtime, &mut sink);
        assert!(
            notices.iter().any(|n| matches!(
                n,
                ShareNotice::Failed(sentence) if sentence == "the display would not open"
            )),
            "a display that never opened was not reported as a failure: {notices:?}"
        );
    }

    #[test]
    fn a_claim_in_flight_does_not_block_the_caller_and_a_stop_still_releases() {
        // The send thread that owns this runtime also pumps audio at a 1 ms
        // tick, so `start` must return while the claim is still in flight;
        // the answer is taken on a later tick. A stop in that window must
        // still give the slot back once the claim is granted.
        let floor = SlowFloor::new(Duration::from_millis(250));
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut notices = Vec::new();
        let began = Instant::now();
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        assert!(
            began.elapsed() < Duration::from_millis(100),
            "start waited for the claim: {:?}",
            began.elapsed()
        );
        assert!(
            runtime.is_claiming() && !runtime.is_sharing(),
            "the share opened before the claim was answered"
        );
        runtime.stop(&mut |n| notices.push(n));
        assert!(notices.contains(&ShareNotice::Stopped));
        // The answer arrives after the stop: the slot is released, and no
        // capture is ever opened for a share the user already ended.
        settle(&mut runtime, &mut notices);
        assert!(
            !runtime.is_sharing(),
            "a cancelled claim opened the capture"
        );
        assert!(
            !notices.contains(&ShareNotice::Started),
            "a cancelled claim reported Started: {notices:?}"
        );
        wait_count(&runtime.floor.releases, 1);
        assert_eq!(
            runtime.floor.releases.load(Ordering::SeqCst),
            1,
            "the granted slot was not given back"
        );
        assert_eq!(runtime.floor.claims.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_teardown_during_a_claim_still_releases_the_granted_slot() {
        // Production teardown calls `stop` once and then drops the runtime; it
        // never pumps `poll` again. A claim still in flight at that moment
        // must therefore hand its grant back from the floor thread itself - if
        // it does not, the room keeps this participant as the presenter and
        // every other would-be sharer gets 409 until this client leaves.
        let floor = SlowFloor::new(Duration::from_millis(150));
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        // The runtime owns the floor; keep a handle so the counters are still
        // readable after the runtime is dropped.
        let floor = Arc::clone(&runtime.floor);
        let mut notices = Vec::new();
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        assert!(runtime.is_claiming());
        runtime.stop(&mut |n| notices.push(n));
        assert!(notices.contains(&ShareNotice::Stopped));
        // The teardown: drop without a later poll. The grant arrives after the
        // drop and must still be given back.
        drop(runtime);
        wait_count(&floor.releases, 1);
        assert_eq!(floor.claims.load(Ordering::SeqCst), 1);
        assert_eq!(
            floor.releases.load(Ordering::SeqCst),
            1,
            "a claim cancelled by teardown did not give its grant back"
        );
    }

    #[test]
    fn a_teardown_during_a_refused_claim_releases_nothing() {
        // The mirror of the granted case, and the whole reason the floor
        // thread tracks whether it holds the slot: a claim still in flight
        // when the runtime is torn down, but one the server would refuse.
        // The queued cancellation runs right after the refusal and must stay
        // silent - a release here would stop whoever really holds the
        // presenter slot, which is exactly the bug the guard prevents.
        let delay = Duration::from_millis(150);
        let floor = SlowFloor::refusing(delay, "the room refused the share: conflict");
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let floor = Arc::clone(&runtime.floor);
        let mut notices = Vec::new();
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        assert!(runtime.is_claiming());
        runtime.stop(&mut |n| notices.push(n));
        assert!(notices.contains(&ShareNotice::Stopped));
        // Drop without a later poll: the refusal and the queued cancellation
        // both land after this point, on the floor thread.
        drop(runtime);
        // Give the floor thread well past its claim delay to run the queued
        // cancellation, then assert it never released. `claims == 1` proves
        // the claim did run, so the deadline is the only race left and it is
        // many times the delay.
        thread::sleep(delay + Duration::from_millis(400));
        assert_eq!(floor.claims.load(Ordering::SeqCst), 1);
        assert_eq!(
            floor.releases.load(Ordering::SeqCst),
            0,
            "a refused claim cancelled by teardown released a slot it never held"
        );
    }

    #[test]
    fn a_stop_releases_the_floor() {
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut notices = Vec::new();
        start_now(&mut runtime, &mut notices);
        assert!(runtime.is_sharing());
        runtime.stop(&mut |n| notices.push(n));
        assert!(!runtime.is_sharing());
        assert!(notices.contains(&ShareNotice::Stopped));
        wait_count(&runtime.floor.releases, 1);
        assert_eq!(runtime.floor.releases.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_synthetic_share_publishes_frames() {
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut notices = Vec::new();
        start_now(&mut runtime, &mut notices);
        assert!(
            runtime.is_sharing(),
            "the claim was granted but no share ran"
        );
        let mut sink = CountingSink::default();
        // The synthetic source paces on the wall clock, so wait a few frame
        // intervals for the first access unit.
        let deadline = Instant::now() + Duration::from_secs(2);
        while sink.written == 0 && Instant::now() < deadline {
            runtime.drain(&mut sink, &mut |n| notices.push(n));
            thread::sleep(Duration::from_millis(10));
        }
        runtime.stop(&mut |n| notices.push(n));
        assert!(sink.written > 0, "the synthetic share published no frames");
        assert_eq!(runtime.published(), sink.written as u64);
    }

    #[test]
    fn dropping_a_sharing_runtime_ends_its_capture_thread() {
        // The runtime's fields drop `send` before `rx`, so a thread that only
        // noticed a dropped queue would never be joined. Dropping a runtime
        // that is mid-share must therefore terminate rather than hang.
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut ignored = Vec::new();
        start_now(&mut runtime, &mut ignored);
        assert!(runtime.is_sharing());
        let began = Instant::now();
        drop(runtime);
        // A guard against a *slow* teardown, not a latency target: a thread
        // that truly hung would block `drop` and never reach this assert. The
        // bound is generous because the test harness runs every runtime test
        // in parallel, each with its own encoder thread, and a loaded machine
        // can stretch a correct teardown past a tight bound.
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "stopping a share took {:?}",
            began.elapsed()
        );
    }

    #[test]
    fn a_pli_bit_becomes_one_forced_keyframe() {
        // The bit is the seam between the session's thread and this one: the
        // session sets it, the capture thread takes it. Reading must clear it,
        // so one set bit becomes exactly one forced keyframe and a storm cannot
        // stack; a meeting with no screen must not honour it at all.
        let pli = AtomicU64::new(0);
        assert!(
            !take_keyframe_request(&pli, true),
            "an unset bit forced a keyframe"
        );
        pli.fetch_or(1, Ordering::SeqCst);
        assert!(
            take_keyframe_request(&pli, true),
            "a set bit did not force a keyframe"
        );
        assert_eq!(pli.load(Ordering::SeqCst), 0, "the bit outlived its frame");
        assert!(
            !take_keyframe_request(&pli, true),
            "one set bit forced two keyframes"
        );
        // A storm: several sets before a read still yield one keyframe, and the
        // read after them is clear.
        pli.fetch_or(1, Ordering::SeqCst);
        pli.fetch_or(1, Ordering::SeqCst);
        assert!(
            take_keyframe_request(&pli, true),
            "a storm did not force one"
        );
        assert!(
            !take_keyframe_request(&pli, true),
            "the storm left the bit set"
        );
        // A meeting with no screen ignores the bit rather than consuming it.
        pli.fetch_or(1, Ordering::SeqCst);
        assert!(
            !take_keyframe_request(&pli, false),
            "a screen-less meeting forced a keyframe"
        );
        assert_eq!(
            pli.load(Ordering::SeqCst),
            1,
            "a screen-less meeting consumed the bit"
        );
    }

    /// A sink that records each screen access unit's timestamp, so a test can
    /// assert the clock the worker stamped.
    #[derive(Default)]
    struct TimestampSink {
        rtp: Vec<u64>,
    }

    impl PacketSink for TimestampSink {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            false
        }

        fn write_screen(&mut self, packet: &ScreenPacket) -> bool {
            self.rtp.push(packet.rtp_ms);
            true
        }
    }

    #[test]
    fn the_requested_capture_target_reaches_the_open_factory() {
        // The dock picks a display; the runtime must hand that exact target to
        // the factory that opens the capture. The factory is a recording fake,
        // so no display is touched and both a default and a numbered choice are
        // covered.
        for target in [CaptureTarget::Primary, CaptureTarget::Monitor(1)] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let recorder = Arc::clone(&seen);
            let open: OpenSource = Arc::new(move |requested: CaptureTarget| {
                recorder.lock().unwrap().push(requested);
                Ok(ScreenSource::Synthetic(
                    openroom_client_media::synthetic::SyntheticSource::new(
                        SCREEN_WIDTH,
                        SCREEN_HEIGHT,
                        30,
                        1,
                    ),
                ))
            });
            let floor = FakeFloor::new();
            let mut runtime = ScreenRuntime::new(
                floor,
                Arc::new(AtomicU64::new(0)),
                true,
                true,
                open,
                preview(),
                crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
            );
            let mut notices = Vec::new();
            runtime.start(target.clone(), &mut |n| notices.push(n));
            settle(&mut runtime, &mut notices);
            wait_for_opens(&seen, 1);
            assert_eq!(
                seen.lock()
                    .expect("the open recorder is not poisoned")
                    .as_slice(),
                std::slice::from_ref(&target),
                "the runtime did not pass {target:?} to the open factory"
            );
            runtime.stop(&mut |n| notices.push(n));
        }
    }

    #[test]
    fn a_second_share_opens_the_display_chosen_for_it() {
        // A restart must not reuse the first share's display: the picker hands
        // the runtime a target on every start, and a runtime that kept the old
        // one would capture a monitor the person did not choose for the new
        // share. One runtime, two starts, so the second `start` is the only
        // thing that can update the target.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let open: OpenSource = Arc::new(move |requested: CaptureTarget| {
            recorder.lock().unwrap().push(requested);
            Ok(ScreenSource::Synthetic(
                openroom_client_media::synthetic::SyntheticSource::new(
                    SCREEN_WIDTH,
                    SCREEN_HEIGHT,
                    30,
                    1,
                ),
            ))
        });
        let mut runtime = ScreenRuntime::new(
            FakeFloor::new(),
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            open,
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut notices = Vec::new();
        for target in [CaptureTarget::Primary, CaptureTarget::Monitor(1)] {
            runtime.start(target.clone(), &mut |n| notices.push(n));
            settle(&mut runtime, &mut notices);
            assert!(runtime.is_sharing(), "the {target:?} share did not start");
            runtime.stop(&mut |n| notices.push(n));
        }
        assert_eq!(
            seen.lock()
                .expect("the open recorder is not poisoned")
                .as_slice(),
            &[CaptureTarget::Primary, CaptureTarget::Monitor(1)],
            "a restarted share opened the display from the first share"
        );
    }

    #[test]
    fn a_share_publishes_a_preview_frame_and_a_stop_clears_it() {
        // Defect A: the encoded frame was dropped, so nothing reached the UI and
        // a local presenter's Stage was the camera grid. The capture thread
        // publishes the frame it encodes; a stop must clear it so a stale picture
        // cannot outlive the share.
        let slot = preview();
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            Arc::clone(&slot),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut notices = Vec::new();
        start_now(&mut runtime, &mut notices);
        assert!(runtime.is_sharing());
        // The synthetic source paces on the wall clock, so wait a couple of
        // frame intervals. The first frame is generation zero, so a non-zero
        // generation also proves the slot keeps being replaced.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let generation = slot.lock().unwrap().as_ref().map(|frame| frame.generation);
            if generation.is_some_and(|generation| generation > 0) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no preview frame was published during the share"
            );
            thread::sleep(Duration::from_millis(5));
        }
        runtime.stop(&mut |n| notices.push(n));
        assert!(
            slot.lock().unwrap().is_none(),
            "a stopped share left a preview frame for the Stage to draw"
        );
    }

    #[test]
    fn the_pacer_waits_out_the_rest_of_the_interval_when_it_is_early() {
        // Defect C was a sleep *after* the work, so the period was work + interval.
        // Absolute-deadline pacing plans from the previous deadline instead: an
        // iteration that finished early waits only the remainder.
        let interval = Duration::from_millis(33);
        let now = Instant::now();
        let next = now - Duration::from_millis(10);
        let (deadline, wait) = pace(next, now, interval);
        assert_eq!(deadline, next + interval, "the deadline must not slide");
        assert_eq!(
            wait,
            Some(Duration::from_millis(23)),
            "an early loop must wait the remainder of the interval, not the whole one"
        );
    }

    #[test]
    fn the_pacer_ticks_at_once_when_it_is_on_time_or_slightly_late() {
        // A loop a few milliseconds behind must not stretch the next frame: it
        // runs now and keeps the original cadence, so the error never compounds.
        let interval = Duration::from_millis(33);
        let now = Instant::now();

        let on_time = now - interval;
        let (deadline, wait) = pace(on_time, now, interval);
        assert_eq!(deadline, now, "an on-time loop keeps its deadline");
        assert_eq!(wait, None, "an on-time loop must not sleep");

        let slightly_late = now - Duration::from_millis(40);
        let (deadline, wait) = pace(slightly_late, now, interval);
        assert_eq!(
            deadline,
            slightly_late + interval,
            "being a few milliseconds late must not move the deadline"
        );
        assert_eq!(wait, None, "a slightly late loop must not sleep");
    }

    #[test]
    fn the_pacer_resyncs_instead_of_bursting_after_a_whole_interval_behind() {
        // A slow encode or a stalled display can fall far behind. Emitting a
        // catch-up burst would stamp a run of frames with near-identical times,
        // so the pacer drops the backlog and re-bases the deadline on now.
        let interval = Duration::from_millis(33);
        let now = Instant::now();
        let next = now - Duration::from_millis(200);
        let (deadline, wait) = pace(next, now, interval);
        assert_eq!(deadline, now, "a whole interval behind must resync to now");
        assert_eq!(wait, None, "the resync ticks immediately");
    }

    #[test]
    fn the_hw_1080p_tier_is_pinned_at_4mbps() {
        use ScreenCeiling::Hw1080p;
        // Phase 2: the true 1920x1080 hardware box is 4 Mbps end to end -
        // tier curve anchor, family cap, proportional bitrate and box.
        assert_eq!(
            openroom_client_media::encode::SCREEN_1080P_CAP_BPS,
            4_000_000
        );
        assert_eq!(Hw1080p.tier_bps(), 4_000_000);
        assert_eq!(screen_bps_for(1920 * 1080, Hw1080p), 4_000_000);
        assert_eq!(
            encode_box_for(1920, 1080, Hw1080p, None),
            (1920, 1080, 4_000_000)
        );
    }

    #[test]
    fn encode_box_for_fits_the_source_into_the_ceiling_box_by_tier() {
        use ScreenCeiling::{Hw1080p, Sw720p};
        // Hardware ceiling (Phase 2): a 1080p (or larger) source is sent
        // at 1080p on the 4 Mbps tier; a 720p source inside the hardware
        // box reads the 1080p curve's proportional bitrate (1,777,777);
        // smaller sources keep their own size (never upscaled) at the
        // proportional bitrate.
        assert_eq!(
            encode_box_for(1920, 1080, Hw1080p, None),
            (1920, 1080, 4_000_000)
        );
        assert_eq!(
            encode_box_for(2560, 1440, Hw1080p, None),
            (1920, 1080, 4_000_000)
        );
        assert_eq!(
            encode_box_for(1280, 720, Hw1080p, None),
            (1280, 720, 1_777_777)
        );
        // 640x360 is 1/9 of 1080p's pixels: the 1080p curve gives
        // floor(4,000,000 / 9) = 444,444.
        assert_eq!(encode_box_for(640, 360, Hw1080p, None), (640, 360, 444_444));
        // Software ceiling: the same 720p box on the software tier curve
        // (2,500,000 bps at 720p), proportional below it.
        assert_eq!(
            encode_box_for(1920, 1080, Sw720p, None),
            (1280, 720, 2_500_000)
        );
        assert_eq!(
            encode_box_for(2560, 1440, Sw720p, None),
            (1280, 720, 2_500_000)
        );
        assert_eq!(
            encode_box_for(1280, 720, Sw720p, None),
            (1280, 720, 2_500_000)
        );
        assert_eq!(encode_box_for(640, 360, Sw720p, None), (640, 360, 625_000));
        // Odd source dimensions come out even and inside the box, exactly as
        // fit_even decides, at the proportional bitrate of the fitted size:
        // 1919x1079 floors to 1918x1078 under the hardware ceiling
        // (4,000,000 * 1918*1078 / (1920*1080) by integer division), and
        // 1365x767 fits the software box to 1280x718.
        assert_eq!(
            encode_box_for(1919, 1079, Hw1080p, None),
            (1918, 1078, 3_988_433)
        );
        let (w, h, bps) = encode_box_for(1365, 767, Sw720p, None);
        assert_eq!((w, h), fit_even(1365, 767, SCREEN_WIDTH, SCREEN_HEIGHT));
        assert_eq!((w, h, bps), (1280, 718, 2_493_055));
        assert!(
            w % 2 == 0 && h % 2 == 0 && w <= SCREEN_WIDTH && h <= SCREEN_HEIGHT,
            "the odd fit escaped the box or an axis: {w}x{h}"
        );
        // The proportional floor: a tiny box still gets the minimum bitrate.
        assert_eq!(encode_box_for(320, 180, Hw1080p, None), (320, 180, 300_000));
        assert_eq!(encode_box_for(320, 180, Sw720p, None), (320, 180, 300_000));
    }

    #[test]
    fn the_env_height_cap_only_lowers_the_ceiling_box() {
        use ScreenCeiling::{Hw1080p, Sw720p};
        // A 540 cap lowers either family's box to the 960x540 16:9 box, at
        // each family's proportional bitrate: the hardware envelope gives
        // 1,000,000 there (1080p curve: quarter of the pixels at 4 Mbps),
        // the software curve 1,406,250.
        assert_eq!(
            encode_box_for(1920, 1080, Hw1080p, Some(540)),
            (960, 540, 1_000_000)
        );
        assert_eq!(
            encode_box_for(1920, 1080, Sw720p, Some(540)),
            (960, 540, 1_406_250)
        );
        // A cap above the family ceiling never raises it: Sw stays at
        // 720p under a 2160 cap, and Hw stays at its own 1080p.
        assert_eq!(
            encode_box_for(1920, 1080, Sw720p, Some(2160)),
            (1280, 720, 2_500_000)
        );
        assert_eq!(
            encode_box_for(1920, 1080, Hw1080p, Some(2160)),
            (1920, 1080, 4_000_000)
        );
        // The 360 floor, through the parser, caps to a 640x360 box.
        assert_eq!(parse_screen_max_height(Some("100")), Some(360));
        assert_eq!(
            encode_box_for(1920, 1080, Hw1080p, Some(360)),
            (640, 360, 444_444)
        );
        assert_eq!(
            encode_box_for(1920, 1080, Sw720p, Some(360)),
            (640, 360, 625_000)
        );
        // Garbage parses to None, which is the backend family's default.
        assert_eq!(
            encode_box_for(
                1920,
                1080,
                Hw1080p,
                parse_screen_max_height(Some("garbage"))
            ),
            (1920, 1080, 4_000_000)
        );
    }

    #[test]
    fn parse_screen_max_height_clamps_numeric_and_ignores_garbage() {
        assert_eq!(parse_screen_max_height(None), None);
        assert_eq!(parse_screen_max_height(Some("")), None);
        assert_eq!(parse_screen_max_height(Some("   ")), None);
        assert_eq!(parse_screen_max_height(Some("garbage")), None);
        assert_eq!(parse_screen_max_height(Some("12.5")), None);
        assert_eq!(parse_screen_max_height(Some("-540")), None);
        assert_eq!(parse_screen_max_height(Some("540")), Some(540));
        assert_eq!(parse_screen_max_height(Some(" 720 ")), Some(720));
        assert_eq!(parse_screen_max_height(Some("360")), Some(360));
        assert_eq!(parse_screen_max_height(Some("2160")), Some(2160));
        assert_eq!(
            parse_screen_max_height(Some("100")),
            Some(360),
            "a below-range numeric clamps to the floor"
        );
        assert_eq!(parse_screen_max_height(Some("0")), Some(360));
        assert_eq!(
            parse_screen_max_height(Some("9999")),
            Some(2160),
            "an above-range numeric clamps to the cap"
        );
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn a_rect_is_covered_by_itself_its_quadrants_and_larger_rects() {
        let target = rect(0, 0, 100, 80);
        assert!(is_rect_fully_covered(target, &[target]), "one exact cover");
        assert!(
            is_rect_fully_covered(
                target,
                &[
                    rect(0, 0, 50, 40),
                    rect(50, 0, 50, 40),
                    rect(0, 40, 50, 40),
                    rect(50, 40, 50, 40),
                ]
            ),
            "four quadrants tile the target"
        );
        assert!(
            is_rect_fully_covered(target, &[rect(-50, -50, 500, 500)]),
            "an occluder larger than the target covers it"
        );
        // An L-shape union with the bottom-right quadrant missing leaves a
        // notch: not covered.
        assert!(
            !is_rect_fully_covered(target, &[rect(0, 0, 100, 40), rect(0, 40, 50, 40)]),
            "an L-shaped union with a notch must not cover"
        );
    }

    #[test]
    fn a_peek_of_one_pixel_and_disjoint_occluders_are_not_coverage() {
        let target = rect(0, 0, 100, 80);
        assert!(
            !is_rect_fully_covered(target, &[rect(0, 0, 99, 80)]),
            "a 1 px peek on the right is not covered"
        );
        assert!(
            !is_rect_fully_covered(target, &[rect(0, 0, 100, 79)]),
            "a 1 px peek at the bottom is not covered"
        );
        assert!(
            !is_rect_fully_covered(target, &[rect(0, 0, 40, 80), rect(60, 0, 40, 80)]),
            "disjoint occluders with a gap must not cover"
        );
        assert!(
            !is_rect_fully_covered(target, &[]),
            "no occluders never cover a real target"
        );
        assert!(
            !is_rect_fully_covered(target, &[rect(500, 500, 10, 10)]),
            "an occluder that misses the target contributes nothing"
        );
    }

    #[test]
    fn empty_targets_are_vacuously_covered_and_negative_coordinates_work() {
        assert!(
            is_rect_fully_covered(rect(0, 0, 0, 80), &[]),
            "a zero-width target is vacuously covered"
        );
        assert!(
            is_rect_fully_covered(rect(10, 10, -5, 80), &[]),
            "a negative-width target is vacuously covered"
        );
        // Triple-monitor layout: the target sits at negative coordinates.
        let target = rect(-1920, -100, 800, 600);
        assert!(
            is_rect_fully_covered(target, &[rect(-2000, -200, 1000, 800)]),
            "a negative-coordinate target under a larger occluder is covered"
        );
        assert!(
            !is_rect_fully_covered(target, &[rect(-1920, -100, 799, 600)]),
            "the same target with a 1 px peek at negative coordinates is not"
        );
        // Overlapping (not merely tiling) occluders still cover.
        assert!(
            is_rect_fully_covered(
                rect(0, 0, 100, 100),
                &[rect(0, 0, 80, 100), rect(20, 0, 80, 100)]
            ),
            "overlapping occluders cover"
        );
    }

    #[test]
    fn the_capture_health_classifier_follows_its_priority_table() {
        let facts = |target_exists, target_iconic, self_rects_cover, others_cover, all_cover| {
            CaptureHealthFacts {
                target_exists,
                target_iconic,
                tab_paused: false,
                self_rects_cover,
                others_cover,
                all_cover,
            }
        };
        // A static, fully visible window is Active: no cover at all.
        assert_eq!(
            classify_capture_health(facts(true, false, false, false, false)),
            CaptureHealth::Active
        );
        assert_eq!(
            classify_capture_health(facts(false, false, false, false, false)),
            CaptureHealth::TargetClosed,
            "a gone target is closed whatever else holds"
        );
        assert_eq!(
            classify_capture_health(facts(false, true, true, true, true)),
            CaptureHealth::TargetClosed,
            "closed outranks minimized and covered"
        );
        assert_eq!(
            classify_capture_health(facts(true, true, true, true, true)),
            CaptureHealth::Minimized,
            "iconic outranks covered"
        );
        // The tab-lock pause ranks below closed and minimized, above covered.
        assert_eq!(
            classify_capture_health(CaptureHealthFacts {
                tab_paused: true,
                ..facts(true, false, false, true, true)
            }),
            CaptureHealth::PausedWrongTab,
            "paused outranks covered by others"
        );
        assert_eq!(
            classify_capture_health(CaptureHealthFacts {
                tab_paused: true,
                ..facts(true, true, true, true, true)
            }),
            CaptureHealth::Minimized,
            "iconic outranks paused"
        );
        assert_eq!(
            classify_capture_health(CaptureHealthFacts {
                tab_paused: true,
                ..facts(false, false, false, false, false)
            }),
            CaptureHealth::TargetClosed,
            "a gone target outranks paused"
        );
        assert_eq!(
            classify_capture_health(CaptureHealthFacts {
                tab_paused: true,
                ..facts(true, false, false, false, false)
            }),
            CaptureHealth::PausedWrongTab,
            "paused alone is paused"
        );
        assert_eq!(
            classify_capture_health(facts(true, false, true, false, true)),
            CaptureHealth::OccludedBySelf,
            "self alone covers"
        );
        assert_eq!(
            classify_capture_health(facts(true, false, true, true, true)),
            CaptureHealth::OccludedBySelf,
            "self alone still wins when others also cover"
        );
        assert_eq!(
            classify_capture_health(facts(true, false, false, false, true)),
            CaptureHealth::OccludedBySelf,
            "joint cover where others alone fall short counts as by-self"
        );
        assert_eq!(
            classify_capture_health(facts(true, false, false, true, true)),
            CaptureHealth::OccludedByOther,
            "others alone cover, self not needed"
        );
        assert_eq!(
            classify_capture_health(facts(true, false, false, true, false)),
            CaptureHealth::Active,
            "inconsistent facts (others cover but all does not) stay Active"
        );
    }

    #[test]
    fn a_monitor_target_is_never_probed_into_a_warning() {
        assert_eq!(
            probe_capture_health(CaptureTarget::Primary, false),
            CaptureHealth::Active
        );
        assert_eq!(
            probe_capture_health(CaptureTarget::Monitor(1), false),
            CaptureHealth::Active
        );
        // A monitor (or primary) target carries no tab-lock, so even a paused
        // flag handed to the probe cannot warn on it.
        assert_eq!(
            probe_capture_health(CaptureTarget::Primary, true),
            CaptureHealth::Active
        );
        assert_eq!(
            probe_capture_health(CaptureTarget::Monitor(1), true),
            CaptureHealth::Active
        );
    }

    #[test]
    fn tab_pause_notice_speaks_only_on_the_two_edges() {
        assert_eq!(
            tab_pause_notice(false, CaptureHealth::PausedWrongTab),
            Some((true, ShareNotice::TabPaused)),
            "entering the pause notifies once"
        );
        assert_eq!(
            tab_pause_notice(true, CaptureHealth::Active),
            Some((false, ShareNotice::TabResumed)),
            "returning to active resumes once"
        );
        // Every other (previous, health) pair is silent: a repeated edge, a
        // non-tab health, and leaving paused for anything but Active.
        let silent: [(bool, CaptureHealth); 10] = [
            (false, CaptureHealth::Active),
            (false, CaptureHealth::Minimized),
            (false, CaptureHealth::OccludedBySelf),
            (false, CaptureHealth::OccludedByOther),
            (false, CaptureHealth::TargetClosed),
            (true, CaptureHealth::PausedWrongTab),
            (true, CaptureHealth::Minimized),
            (true, CaptureHealth::OccludedBySelf),
            (true, CaptureHealth::OccludedByOther),
            (true, CaptureHealth::TargetClosed),
        ];
        for (prev, health) in silent {
            assert_eq!(
                tab_pause_notice(prev, health),
                None,
                "prev={prev} health={health:?} must stay silent"
            );
        }
    }

    #[test]
    fn the_tab_gate_decision_follows_its_matrix() {
        // Active encodes only when neither witness disagrees.
        assert_eq!(
            tab_gate_decision(TabLockState::Active, false, false),
            TabGateHit::Encode
        );
        assert_eq!(
            tab_gate_decision(TabLockState::Active, true, false),
            TabGateHit::DropPending,
            "an epoch mismatch holds the frame for verification"
        );
        assert_eq!(
            tab_gate_decision(TabLockState::Active, false, true),
            TabGateHit::DropPending,
            "a title mismatch holds the frame for verification"
        );
        assert_eq!(
            tab_gate_decision(TabLockState::Active, true, true),
            TabGateHit::DropPending
        );
        // Pending holds whatever the witnesses say.
        for (epoch, title) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                tab_gate_decision(TabLockState::PendingVerify, epoch, title),
                TabGateHit::DropPending,
                "pending holds (epoch={epoch}, title={title})"
            );
        }
        // Paused and closed are the state's own word, witnesses aside.
        for (epoch, title) in [(false, false), (true, true)] {
            assert_eq!(
                tab_gate_decision(TabLockState::PausedWrongTab, epoch, title),
                TabGateHit::DropPaused,
                "paused holds live frames (epoch={epoch}, title={title})"
            );
            assert_eq!(
                tab_gate_decision(TabLockState::TabClosed, epoch, title),
                TabGateHit::EndTabClosed,
                "closed ends the share (epoch={epoch}, title={title})"
            );
        }
    }

    #[test]
    fn screen_ceiling_follows_the_policy_then_the_resolved_backend() {
        // The opening (pre-backend) ceiling is seeded from the policy:
        // SoftwareOnly at once to 720p, Auto/HardwareOnly optimistic.
        assert_eq!(
            ScreenCeiling::from_choice(HwEncodeChoice::Software),
            ScreenCeiling::Sw720p
        );
        assert_eq!(
            ScreenCeiling::from_choice(HwEncodeChoice::Auto),
            ScreenCeiling::Hw1080p
        );
        assert_eq!(
            ScreenCeiling::from_choice(HwEncodeChoice::Hardware),
            ScreenCeiling::Hw1080p
        );
        // Thereafter it follows the encoder's resolved backend name: only
        // mf-hw earns the 1080p box.
        assert_eq!(ScreenCeiling::from_backend("mf-hw"), ScreenCeiling::Hw1080p);
        assert_eq!(
            ScreenCeiling::from_backend("openh264"),
            ScreenCeiling::Sw720p
        );
        assert_eq!(
            ScreenCeiling::from_backend("vaapi"),
            ScreenCeiling::Sw720p,
            "an unknown backend must not earn the hardware box"
        );
        // A latched step-down wins over a hardware backend; unlatched, the
        // backend alone decides.
        assert_eq!(desired_screen_ceiling("mf-hw", true), ScreenCeiling::Sw720p);
        assert_eq!(
            desired_screen_ceiling("openh264", true),
            ScreenCeiling::Sw720p
        );
        assert_eq!(
            desired_screen_ceiling("mf-hw", false),
            ScreenCeiling::Hw1080p
        );
        assert_eq!(
            desired_screen_ceiling("openh264", false),
            ScreenCeiling::Sw720p
        );
    }

    #[test]
    fn the_over_budget_guard_builds_resets_and_latches_only_above_720p() {
        // The streak builds on consecutive over-budget encodes and trips
        // at thirty of them.
        let mut streak = 0;
        for _ in 0..29 {
            streak = next_over_budget_streak(30.0, streak);
        }
        assert_eq!(streak, 29);
        assert!(
            !over_budget(30.0, streak),
            "29 consecutive over-budget encodes tripped the guard"
        );
        streak = next_over_budget_streak(30.0, streak);
        assert_eq!(streak, 30);
        assert!(
            over_budget(30.0, streak),
            "30 consecutive over-budget encodes did not trip the guard"
        );
        // Any in-budget encode resets it, and the budget edge is exclusive.
        assert_eq!(next_over_budget_streak(10.0, streak), 0);
        assert_eq!(
            next_over_budget_streak(26.0, 5),
            0,
            "an encode exactly at budget is in budget"
        );
        assert_eq!(next_over_budget_streak(26.1, 5), 6);
        assert!(!over_budget(26.0, 30));
        assert!(
            !over_budget(10.0, 30),
            "a fast encode is never over budget, whatever the streak"
        );
        // Latch conditions: the tripping encode, from a box taller than
        // 720p, not already latched. At or below 720p it is a no-op.
        assert!(guard_should_step_down(30.0, 30, 1080, false));
        assert!(!guard_should_step_down(30.0, 29, 1080, false));
        assert!(
            !guard_should_step_down(30.0, 30, 720, false),
            "at 720p the guard is a no-op"
        );
        assert!(
            !guard_should_step_down(30.0, 30, 540, false),
            "below 720p the guard is a no-op"
        );
        assert!(
            !guard_should_step_down(30.0, 30, 1080, true),
            "already latched: no second step-down"
        );
    }

    #[test]
    fn governor_warmup_excludes_cold_start_costs_and_seeds_from_the_fourth_sample() {
        // Intentional spec change from the old interval ladder: the
        // first three encodes are warm-up. Their costs (here a cold
        // start spike that would clamp to 50 ms each) are excluded
        // entirely, the EMA stays unseeded through them, and the first
        // sample after warm-up seeds it.
        let mut governor = ScreenGovernor::new();
        for (index, cost) in [120.0, 90.0, 63.0].into_iter().enumerate() {
            let now = index as f64 * 0.25;
            assert_eq!(governor.on_encode(cost, now), None);
            assert_eq!(governor.ema_ms, None, "warm-up seeded the EMA");
        }
        assert_eq!(governor.warmup_left, 0);
        assert_eq!(governor.on_encode(10.0, 0.75), None);
        assert_eq!(governor.ema_ms, Some(10.0));
        // Steady 10 ms encodes from here: the EMA never moves, so the
        // warm-up spike above can never demote the share later.
        for step in 1..100 {
            let now = 0.75 + step as f64 * 0.25;
            assert_eq!(governor.on_encode(10.0, now), None);
        }
        assert_eq!(governor.fps, 30);
        assert_eq!(governor.ema_ms, Some(10.0));
        assert_eq!(governor.interval_secs(), 1.0 / 30.0);
    }

    #[test]
    fn governor_demotes_one_rung_at_a_time_on_sustained_overload_and_dwell() {
        // Intentional spec change from the old interval ladder: a move on
        // encode cost now needs a sustained EMA breach plus the minimum
        // dwell, and moves exactly one rung. Warm-up at 10 ms, then
        // 45 ms from the seeding sample (t = 0.75) onward: the EMA is
        // seeded at 45 and stays there, already past both down
        // thresholds. The first change needs 1.5 s of that sustained
        // condition, so it lands at 0.75 + 1.5 = 2.25, to 20 fps (never
        // before). The next sample (2.5) opens the 20-to-15 window,
        // ripe at 4.0, but the minimum dwell from the 2.25 change holds
        // it to 2.25 + 2.5 = 4.75 — and because the sustained timer kept
        // counting during the dwell, it fires at 4.75 rather than 1.5 s
        // after the dwell expires.
        let mut governor = ScreenGovernor::new();
        for index in 0..3 {
            assert_eq!(governor.on_encode(10.0, index as f64 * 0.25), None);
        }
        let mut changes: Vec<(f64, u32)> = Vec::new();
        for step in 0..24 {
            let now = 0.75 + step as f64 * 0.25;
            if let Some(fps) = governor.on_encode(45.0, now) {
                changes.push((now, fps));
            }
        }
        assert_eq!(changes.as_slice(), &[(2.25, 20), (4.75, 15)]);
        assert_eq!(governor.fps, 15);
        assert_eq!(governor.ema_ms, Some(45.0));
        assert_eq!(governor.interval_secs(), 1.0 / 15.0);
    }

    #[test]
    fn governor_holds_the_middle_rung_under_noisy_threshold_costs() {
        // Noisy costs alternating 27 and 29 ms frame to frame for a
        // simulated 20 s: the EMA settles just past the 30-to-20
        // threshold (27) and far from both 20-fps thresholds (42 down,
        // 19 up). The EMA first exceeds 27 at t = 1.0 (seeded at
        // exactly 27 by the t = 0.75 sample) and never returns to it,
        // so exactly one demotion lands, at 1.0 + 1.5 = 2.5, and the
        // cadence then holds at 20 instead of flapping.
        let mut governor = ScreenGovernor::new();
        let mut changes: Vec<(f64, u32)> = Vec::new();
        for step in 0..=80 {
            let now = step as f64 * 0.25;
            let cost = match step {
                0..=2 => 10.0,
                _ if step % 2 == 1 => 27.0,
                _ => 29.0,
            };
            if let Some(fps) = governor.on_encode(cost, now) {
                changes.push((now, fps));
            }
        }
        assert_eq!(changes.as_slice(), &[(2.5, 20)]);
        assert!(changes.len() <= 2, "noisy costs flapped the cadence");
        for window in changes.windows(2) {
            assert!(
                window[1].0 - window[0].0 >= MIN_DWELL_SECS,
                "two changes landed inside one dwell window"
            );
        }
        assert_eq!(governor.fps, 20);
        let ema = governor.ema_ms.expect("the EMA never seeded");
        assert!(
            ema > 27.0 && ema < 29.0,
            "the EMA left its noisy band: {ema}"
        );
    }

    #[test]
    fn governor_recovers_one_rung_at_a_time_on_sustained_underload() {
        // Reach the 15 fps rung the overload way (see the demotion
        // test: changes at 2.25 and 4.75), then feed 15 ms costs from
        // t = 5.0. The EMA decays from 45 as 15 + 30 * 0.85^n and first
        // falls below the 15-to-20 threshold (30) at t = 6.0 (28.31;
        // the sample before is 30.66), so the step up lands at
        // 6.0 + 3.0 = 9.0. That change clears the timers even though
        // the EMA is already below the 20-to-30 threshold (19): the
        // next window only opens at the next sample (9.25) and lands
        // at 12.25, so recovery is one rung per sustained window and
        // never jumps straight back to 30.
        let mut governor = ScreenGovernor::new();
        for index in 0..3 {
            assert_eq!(governor.on_encode(10.0, index as f64 * 0.25), None);
        }
        let mut changes: Vec<(f64, u32)> = Vec::new();
        for step in 0..17 {
            let now = 0.75 + step as f64 * 0.25;
            if let Some(fps) = governor.on_encode(45.0, now) {
                changes.push((now, fps));
            }
        }
        assert_eq!(changes.as_slice(), &[(2.25, 20), (4.75, 15)]);
        changes.clear();
        for step in 0..30 {
            let now = 5.0 + step as f64 * 0.25;
            if let Some(fps) = governor.on_encode(15.0, now) {
                changes.push((now, fps));
            }
        }
        assert_eq!(changes.as_slice(), &[(9.0, 20), (12.25, 30)]);
        assert_eq!(governor.fps, 30);
    }

    #[test]
    fn governor_clamps_a_single_spike_before_it_reaches_the_ema() {
        let mut governor = ScreenGovernor::new();
        for index in 0..3 {
            assert_eq!(governor.on_encode(10.0, index as f64 * 0.25), None);
        }
        assert_eq!(governor.on_encode(10.0, 0.75), None);
        assert_eq!(governor.ema_ms, Some(10.0));
        // One 300 ms frame blends as its clamped 50 ms cost: the EMA
        // moves by exactly 0.15 * (50 - 10), not 0.15 * (300 - 10), and
        // a single spike opens no sustained window.
        assert_eq!(governor.on_encode(300.0, 1.0), None);
        assert_eq!(governor.ema_ms, Some(16.0));
        assert_eq!(governor.over_since, None);
        assert_eq!(governor.fps, 30);
    }

    #[test]
    fn governor_ignores_non_finite_and_negative_costs_entirely() {
        let mut governor = ScreenGovernor::new();
        for (step, bad) in [f64::NAN, -3.0, f64::INFINITY, f64::NEG_INFINITY]
            .into_iter()
            .enumerate()
        {
            assert_eq!(governor.on_encode(bad, step as f64), None);
        }
        assert_eq!(
            governor.warmup_left, WARMUP_FRAMES,
            "a bad sample consumed warm-up"
        );
        assert_eq!(governor.ema_ms, None);
        for index in 0..3 {
            assert_eq!(governor.on_encode(10.0, 10.0 + index as f64 * 0.25), None);
        }
        assert_eq!(governor.on_encode(45.0, 10.75), None);
        assert_eq!(governor.ema_ms, Some(45.0));
        assert_eq!(governor.over_since, Some(10.75));
        // Bad samples far in the future must not update the EMA, move
        // either timer, or fire the (long since ripe) transition.
        for (step, bad) in [f64::NAN, -1.0, f64::INFINITY, f64::NEG_INFINITY]
            .into_iter()
            .enumerate()
        {
            let now = 100.0 + step as f64;
            assert_eq!(governor.on_encode(bad, now), None);
            assert_eq!(governor.ema_ms, Some(45.0));
            assert_eq!(governor.over_since, Some(10.75));
            assert_eq!(governor.under_since, None);
            assert_eq!(governor.fps, 30);
            assert_eq!(governor.last_change_secs, -MIN_DWELL_SECS);
        }
    }

    #[test]
    fn governor_reset_restores_warmup_and_the_top_rung() {
        let mut governor = ScreenGovernor::new();
        for index in 0..3 {
            assert_eq!(governor.on_encode(10.0, index as f64 * 0.25), None);
        }
        // Drive to the 15 fps rung (changes at 2.25 and 4.75, as in
        // the demotion test), then reset as an encoder rebuild does.
        let mut changes: Vec<(f64, u32)> = Vec::new();
        for step in 0..17 {
            let now = 0.75 + step as f64 * 0.25;
            if let Some(fps) = governor.on_encode(45.0, now) {
                changes.push((now, fps));
            }
        }
        assert_eq!(changes.as_slice(), &[(2.25, 20), (4.75, 15)]);
        assert_eq!(governor.fps, 15);
        governor.reset();
        assert_eq!(governor.fps, SCREEN_FPS);
        assert_eq!(governor.ema_ms, None);
        assert_eq!(governor.warmup_left, WARMUP_FRAMES);
        assert_eq!(governor.over_since, None);
        assert_eq!(governor.under_since, None);
        assert_eq!(governor.last_change_secs, -MIN_DWELL_SECS);
        assert_eq!(governor.interval_secs(), 1.0 / f64::from(SCREEN_FPS));
        // Warm-up really is re-armed: the spikes a rebuilt encoder
        // opens with are excluded again and the EMA re-seeds from the
        // first sample after them.
        for (index, cost) in [120.0, 90.0, 63.0].into_iter().enumerate() {
            assert_eq!(governor.on_encode(cost, 5.0 + index as f64 * 0.25), None);
            assert_eq!(governor.ema_ms, None);
        }
        assert_eq!(governor.on_encode(10.0, 5.75), None);
        assert_eq!(governor.ema_ms, Some(10.0));
    }

    #[test]
    fn admit_screen_keyframe_enforces_the_debounce_window() {
        // The first request always goes out. Inside the 300 ms window a
        // request is refused (the caller keeps it pending); at the window's
        // edge it is admitted again. This is the arithmetic that stops a PLI
        // storm from becoming an IDR-per-frame storm.
        let now = Instant::now();
        assert!(
            admit_screen_keyframe(None, now),
            "a first keyframe request was refused"
        );
        let last = now;
        assert!(
            !admit_screen_keyframe(Some(last), last + Duration::from_millis(100)),
            "a keyframe 100 ms after the last was admitted"
        );
        assert!(
            admit_screen_keyframe(Some(last), last + Duration::from_millis(300)),
            "a keyframe 300 ms after the last was refused"
        );
    }

    /// A capture double that yields a scripted run of frame sizes, one size
    /// per frame, then closes. It deliberately does not override
    /// set_target_size: its frames carry their native scripted size (as the
    /// synthetic source's do), so the worker's rescale and encoder-recreate
    /// branch sees every transition. Frames are built with from_planes
    /// because a scripted size may be odd, which YuvFrame::black refuses.
    struct ScriptedSizes {
        script: Vec<(u32, u32)>,
        next: usize,
        serial: u64,
        open: bool,
    }

    impl ScriptedSizes {
        fn new(script: Vec<(u32, u32)>) -> Self {
            Self {
                script,
                next: 0,
                serial: 0,
                open: true,
            }
        }

        fn frame_at(serial: u64, width: u32, height: u32) -> YuvFrame {
            // A different fill per frame, so no two pictures in the run are
            // the same to the encoder; the size is the script's, odd included.
            let fill = 16 + ((serial * 29) % 200) as u8;
            let chroma = ((width / 2) * (height / 2)) as usize;
            YuvFrame::from_planes(
                width,
                height,
                vec![fill; (width * height) as usize],
                vec![128; chroma],
                vec![128; chroma],
            )
        }
    }

    impl Capture for ScriptedSizes {
        fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
            let Some(&(width, height)) = self.script.get(self.next) else {
                // The script is spent: this pull is the close, the same shape
                // a real source takes when its session ends.
                self.open = false;
                return None;
            };
            self.next += 1;
            let serial = self.serial;
            self.serial += 1;
            Some(Self::frame_at(serial, width, height))
        }

        fn dimensions(&self) -> (u32, u32) {
            // The size of the next scripted frame: what the worker fits its
            // opening encoder to, before any frame has been pulled.
            self.script
                .get(self.next)
                .or_else(|| self.script.last())
                .copied()
                .unwrap_or((1280, 720))
        }

        fn is_open(&self) -> bool {
            self.open
        }
    }

    #[test]
    fn a_resized_source_recreates_the_encoder_and_decodes_at_each_fitted_size() {
        // The resize sequence: a 720p source, then 1080p, then a 4:3 panel,
        // then an odd-sized window. Three frames per size, then the source
        // closes so the worker exits on its own. The 1920x1080 step fits to
        // the same 720p box (raw-size keyframe, no recreation); the other two
        // steps change the fitted size and recreate the encoder. Asserts
        // below pin the decoded size runs (the recreate contract) plus a
        // keyframe floor (the opening IDR plus the recreation IDRs; a
        // raw-size-change IDR need not survive as a separate AU).
        let script: Vec<(u32, u32)> = vec![
            (1280, 720),
            (1280, 720),
            (1280, 720),
            (1920, 1080),
            (1920, 1080),
            (1920, 1080),
            (1024, 768),
            (1024, 768),
            (1024, 768),
            (1365, 767),
            (1365, 767),
            (1365, 767),
            // Flush frames: three extra tail frames so the last AUs drain
            // through the final recreation before the source closes.
            (1365, 767),
            (1365, 767),
            (1365, 767),
        ];
        let (tx, rx) = mpsc::sync_channel::<ScreenMsg>(SCREEN_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let slot = preview();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let hw_policy =
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software);
        let worker = thread::spawn(move || {
            screen_send_loop(
                ScriptedSizes::new(script),
                SendLoop {
                    target: CaptureTarget::Primary,
                    pli: &pli,
                    honour_pli: true,
                    base_ms: 0,
                    tx: &tx,
                    preview: &slot,
                    stop: &thread_stop,
                    hw_policy: &hw_policy,
                    env_max_height: None,
                },
            );
        });
        // Drain on this thread while the loop runs on its own, until the
        // source's close ends the share or the deadline passes.
        let mut packets = Vec::new();
        let mut saw_end = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !saw_end && Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ScreenMsg::Packet(packet)) => packets.push(packet),
                Ok(ScreenMsg::CaptureHealth(_)) => {}
                Ok(ScreenMsg::End(_)) => saw_end = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => saw_end = true,
            }
        }
        if !saw_end {
            stop.store(true, Ordering::SeqCst);
        }
        let joined = worker.join();
        assert!(
            saw_end,
            "the scripted share did not end when its source closed ({} packets)",
            packets.len()
        );
        assert!(joined.is_ok(), "the screen send loop panicked");
        assert!(
            packets.len() >= 12,
            "the scripted share published {} access units, wanted at least one per scripted frame minus encoder delay",
            packets.len()
        );
        assert!(packets[0].keyframe, "the opening packet is not a keyframe");
        // A keyframe at the opening and at every transition: the raw-size
        // change at 1080p, and each recreated encoder's first encode.
        // Opening IDR plus a keyframe at (nearly) every transition, so the
        // floor is 3 here and the decoded-dims runs below carry the
        // recreate pin.
        let keyframes = packets.iter().filter(|p| p.keyframe).count();
        assert!(
            keyframes >= 3,
            "expected keyframes at the transitions, got {keyframes}"
        );
        // The recreated encoders really encode at the new fitted sizes:
        // decoding every packet in order yields exactly the fitted-box runs
        // in transition order (consecutive duplicates collapsed). Without
        // the recreate branch the 1024x768 and odd segments would still
        // decode at the opening 1280x720 (rescaled into the stale box),
        // which is what this pins. Packet indices need not line up
        // one-to-one with script frames (recreations and the tail flush),
        // so the decoded run sequence — not packet positions — is the
        // invariant asserted here.
        use openroom_client_media::decode::{OpenH264, VideoDecoder};
        let mut decoder = OpenH264::new().expect("decoder");
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for packet in &packets {
            if let Some(picture) = decoder.decode(&packet.bytes).expect("decode packet") {
                let dims = (picture.width, picture.height);
                if runs.last() != Some(&dims) {
                    runs.push(dims);
                }
            }
        }
        let mut expected: Vec<(u32, u32)> = Vec::new();
        for dims in [
            openroom_client_media::screen::fit_even(1280, 720, SCREEN_WIDTH, SCREEN_HEIGHT),
            openroom_client_media::screen::fit_even(1920, 1080, SCREEN_WIDTH, SCREEN_HEIGHT),
            openroom_client_media::screen::fit_even(1024, 768, SCREEN_WIDTH, SCREEN_HEIGHT),
            openroom_client_media::screen::fit_even(1365, 767, SCREEN_WIDTH, SCREEN_HEIGHT),
        ] {
            if expected.last() != Some(&dims) {
                expected.push(dims);
            }
        }
        assert_eq!(
            runs, expected,
            "decoded size runs do not match the fitted boxes (encoder not recreated?)"
        );
    }

    /// A target-honouring capture double modelling WGC semantics (see
    /// screen_wgc.rs in the media crate): frames come back at the stored
    /// target when it fits inside the current native size, and at the native
    /// size otherwise. A (0, 0) script entry is a minimize gap: frame
    /// returns None once for it without closing, exactly as a zero content
    /// size is skipped while the share stays open. When
    /// clear_target_on_settle is set, the first frame at a new native size
    /// clears the stored target first — the pool-recreate clear — so the
    /// worker sees the native size and recreates/re-asserts from it; with
    /// it unset the stale target fits inside a larger native size and the
    /// frames stay pinned at it (the pre-fix latch).
    struct TargetHonouringSizes {
        script: Vec<(u32, u32)>,
        next: usize,
        serial: u64,
        open: bool,
        prev_entry: Option<(u32, u32)>,
        target: Option<(u32, u32)>,
        clear_target_on_settle: bool,
    }

    impl TargetHonouringSizes {
        fn new(script: Vec<(u32, u32)>, clear_target_on_settle: bool) -> Self {
            Self {
                script,
                next: 0,
                serial: 0,
                open: true,
                prev_entry: None,
                target: None,
                clear_target_on_settle,
            }
        }
    }

    impl Capture for TargetHonouringSizes {
        fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
            let Some(&entry) = self.script.get(self.next) else {
                // The script is spent: this pull is the close.
                self.open = false;
                return None;
            };
            self.next += 1;
            if entry == (0, 0) {
                // Minimize gap: no frame this pull, and the share stays
                // open — the previous native size is unchanged by it.
                return None;
            }
            let changed = self.prev_entry.is_some_and(|prev| prev != entry);
            self.prev_entry = Some(entry);
            if changed && self.clear_target_on_settle {
                self.target = None;
            }
            let serial = self.serial;
            self.serial += 1;
            match self.target {
                Some((tw, th)) if tw <= entry.0 && th <= entry.1 => {
                    Some(ScriptedSizes::frame_at(serial, tw, th))
                }
                _ => Some(ScriptedSizes::frame_at(serial, entry.0, entry.1)),
            }
        }

        fn dimensions(&self) -> (u32, u32) {
            // The target, once one is set, hides the native size — WGC's
            // dimensions shape, and the reason a stale target latches.
            self.target.unwrap_or_else(|| {
                self.script
                    .get(self.next)
                    .or_else(|| self.script.last())
                    .copied()
                    .unwrap_or((1280, 720))
            })
        }

        fn is_open(&self) -> bool {
            self.open
        }

        fn set_target_size(&mut self, width: u32, height: u32) {
            self.target = Some((width, height));
        }
    }

    #[test]
    fn a_minimize_gap_then_expand_recreates_the_encoder_back_to_full_size() {
        // Shrink to 676x720, minimize (the gap yields no frames but does not
        // close the share), expand to 1920x1080, then back to 1280x680. The
        // pool recreate on the expand clears the stale 676x720 target
        // (clear_target_on_settle), so the worker encodes the native expand
        // and recreates back to the full fitted box instead of staying
        // pinned at the shrink size. With the clear disabled this fails:
        // the 1920 segment stays at 676x720 and its fitted run never appears.
        let script: Vec<(u32, u32)> = vec![
            (1280, 680),
            (1280, 680),
            (1280, 680),
            (676, 720),
            (676, 720),
            (676, 720),
            (0, 0),
            (0, 0),
            (1920, 1080),
            (1920, 1080),
            (1920, 1080),
            (1280, 680),
            (1280, 680),
            (1280, 680),
            // Tail frames at the final size, so the last AUs drain through
            // the final recreation before the source closes.
            (1280, 680),
            (1280, 680),
            (1280, 680),
        ];
        let (tx, rx) = mpsc::sync_channel::<ScreenMsg>(SCREEN_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let slot = preview();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let hw_policy =
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software);
        let worker = thread::spawn(move || {
            screen_send_loop(
                TargetHonouringSizes::new(script, true),
                SendLoop {
                    target: CaptureTarget::Primary,
                    pli: &pli,
                    honour_pli: true,
                    base_ms: 0,
                    tx: &tx,
                    preview: &slot,
                    stop: &thread_stop,
                    hw_policy: &hw_policy,
                    env_max_height: None,
                },
            );
        });
        let mut packets = Vec::new();
        let mut saw_end = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !saw_end && Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ScreenMsg::Packet(packet)) => packets.push(packet),
                Ok(ScreenMsg::CaptureHealth(_)) => {}
                Ok(ScreenMsg::End(_)) => saw_end = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => saw_end = true,
            }
        }
        if !saw_end {
            stop.store(true, Ordering::SeqCst);
        }
        let joined = worker.join();
        assert!(
            saw_end,
            "the scripted share did not end when its source closed ({} packets)",
            packets.len()
        );
        assert!(joined.is_ok(), "the screen send loop panicked");
        assert!(
            !packets.is_empty(),
            "the scripted share published no access units"
        );
        assert!(packets[0].keyframe, "the opening packet is not a keyframe");
        use openroom_client_media::decode::{OpenH264, VideoDecoder};
        let mut decoder = OpenH264::new().expect("decoder");
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for packet in &packets {
            if let Some(picture) = decoder.decode(&packet.bytes).expect("decode packet") {
                let dims = (picture.width, picture.height);
                if runs.last() != Some(&dims) {
                    runs.push(dims);
                }
            }
        }
        let mut expected: Vec<(u32, u32)> = Vec::new();
        for dims in [
            openroom_client_media::screen::fit_even(1280, 680, SCREEN_WIDTH, SCREEN_HEIGHT),
            openroom_client_media::screen::fit_even(676, 720, SCREEN_WIDTH, SCREEN_HEIGHT),
            openroom_client_media::screen::fit_even(1920, 1080, SCREEN_WIDTH, SCREEN_HEIGHT),
            openroom_client_media::screen::fit_even(1280, 680, SCREEN_WIDTH, SCREEN_HEIGHT),
        ] {
            if expected.last() != Some(&dims) {
                expected.push(dims);
            }
        }
        assert_eq!(
            runs, expected,
            "decoded size runs do not match the fitted boxes (stuck at the shrink size?)"
        );
    }

    #[test]
    fn a_paced_share_stamps_each_access_unit_with_its_capture_clock() {
        // The wire clock must reflect when the picture was captured, not a frame
        // index: encode jitter and a dropped pull would otherwise make rtp_ms
        // drift away from the media. The fault double yields a frame on every
        // poll, so this pins the timestamp source without asserting a rate (a
        // wall-clock rate check is load-flaky on a busy builder; the `pace` unit
        // tests above cover the cadence arithmetic exactly).
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            fault(u32::MAX),
            preview(),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let mut notices = Vec::new();
        let began = Instant::now();
        start_now(&mut runtime, &mut notices);
        let mut sink = TimestampSink::default();
        let deadline = began + Duration::from_secs(30);
        while sink.rtp.len() < 4 && Instant::now() < deadline {
            runtime.drain(&mut sink, &mut |n| notices.push(n));
            thread::sleep(Duration::from_millis(5));
        }
        runtime.stop(&mut |n| notices.push(n));
        assert!(
            sink.rtp.len() >= 4,
            "the share published {} access units, wanted 4",
            sink.rtp.len()
        );
        assert!(
            sink.rtp.windows(2).all(|pair| pair[1] > pair[0]),
            "rtp_ms did not strictly increase: {:?}",
            sink.rtp
        );
        // The first stamp is the share's base plus a capture time, not a
        // hardcoded zero, and it is measured on the same clock that started the
        // share.
        let wall = began.elapsed().as_millis() as u64;
        assert!(
            sink.rtp[0] <= wall,
            "rtp_ms {} claims a capture in the future (wall {wall})",
            sink.rtp[0]
        );
    }
    /// A constant-picture source for the policy-flip test: every frame is
    /// byte-identical, so the screen encoder's scene-cut detector and its
    /// two-second IDR floor stay silent inside the test window — the only
    /// post-flip IDR that can appear is the policy swap's forced one
    /// (ScriptedSizes changes fill per frame, which trips scene-cut IDRs
    /// and would mask a missing swap).
    struct ConstFillSizes {
        frames_left: usize,
        width: u32,
        height: u32,
    }

    impl Capture for ConstFillSizes {
        fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
            if self.frames_left == 0 {
                return None;
            }
            self.frames_left -= 1;
            let mut frame = YuvFrame::black(self.width, self.height);
            frame.y.iter_mut().for_each(|b| *b = 128);
            Some(frame)
        }

        fn dimensions(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        fn is_open(&self) -> bool {
            self.frames_left > 0
        }
    }

    #[test]
    fn a_policy_flip_mid_share_recreates_the_encoder_and_forces_a_keyframe() {
        // The settings screen's hardware-policy flip lands on the shared
        // atomic while a share is running: the send loop must notice on a
        // later frame, recreate the encoder at the current fitted size, and
        // put a keyframe on the wire after the flip. The opening choice is
        // Software (the test-host property every runtime test above relies
        // on); the flip goes to Auto, which resolves to whatever this host
        // offers (hardware MF or OpenH264) — so the assertion is only the
        // recreate's keyframe, never a backend name.
        //
        // Negative control: deleting the per-frame policy check in
        // screen_send_loop leaves the opening encoder running, no packet
        // after the flip is a keyframe, and this test fails.
        let frames_total = 45;
        let (tx, rx) = mpsc::sync_channel::<ScreenMsg>(SCREEN_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let slot = preview();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let hw_policy =
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software);
        let flipper = Arc::clone(&hw_policy);
        let worker = thread::spawn(move || {
            screen_send_loop(
                ConstFillSizes {
                    frames_left: frames_total,
                    width: 1280,
                    height: 720,
                },
                SendLoop {
                    target: CaptureTarget::Primary,
                    pli: &pli,
                    honour_pli: true,
                    base_ms: 0,
                    tx: &tx,
                    preview: &slot,
                    stop: &thread_stop,
                    hw_policy: &hw_policy,
                    env_max_height: None,
                },
            );
        });
        let auto_code = crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Auto)
            .load(Ordering::Relaxed);
        let mut packets = Vec::new();
        let mut flip_index: Option<usize> = None;
        let mut saw_end = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !saw_end && Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ScreenMsg::Packet(packet)) => {
                    packets.push(packet);
                    if flip_index.is_none() && packets.len() >= 3 {
                        flipper.store(auto_code, Ordering::Relaxed);
                        flip_index = Some(packets.len());
                    }
                }
                Ok(ScreenMsg::CaptureHealth(_)) => {}
                Ok(ScreenMsg::End(_)) => saw_end = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => saw_end = true,
            }
        }
        if !saw_end {
            stop.store(true, Ordering::SeqCst);
        }
        let joined = worker.join();
        assert!(joined.is_ok(), "the screen send loop panicked");
        let flip_index = flip_index.expect("the policy flip never landed");
        assert!(
            packets.len() > flip_index + 4,
            "the share ended too soon after the flip ({} packets)",
            packets.len()
        );
        assert!(packets[0].keyframe, "the opening packet is not a keyframe");
        // The recreate fires on the first frame processed after the flip,
        // so an IDR lands within the first two packets after it (one packet
        // of slack for the flip landing between the worker's read of the
        // atomic and its encode). A natural GOP IDR tens of frames later
        // must NOT satisfy this: that is what pins the swap itself.
        assert!(
            packets[flip_index..flip_index + 2]
                .iter()
                .any(|packet| packet.keyframe),
            "no keyframe followed the mid-share policy flip"
        );
    }
}
