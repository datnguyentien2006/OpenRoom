//! Mapping between screen pixels and canvas-normalised coordinates.
//!
//! A whiteboard sheet is a 16:9 logical rectangle. The widget that hosts
//! the canvas fits that rectangle into its own pixel size with
//! [`fit_contain`] (letterboxed, centred) and converts pointer positions
//! with [`ContentRect::screen_to_norm`] and back with
//! [`ContentRect::norm_to_screen`]. Pointer positions outside the fitted
//! rect are refused (`None`), never clamped onto the sheet edge, so a
//! click in the letterbox margin cannot draw at `x = 0`.
//!
//! Screen annotation (Turn 3) reuses the same type with the shared
//! screen's own aspect; only the `aspect` argument changes.
//! [`MonitorRect`] maps one monitor's physical pixel rectangle (arbitrary,
//! possibly negative origin, DPI scale) into the same normalised space.

use openroom_proto::canvas::NormPoint;

/// The whiteboard sheet's width/height ratio: 16:9.
pub const WHITEBOARD_ASPECT: f32 = 16.0 / 9.0;
/// Alias for [`WHITEBOARD_ASPECT`], named for the sheet's aspect ratio.
pub const ASPECT_RATIO: f32 = WHITEBOARD_ASPECT;
/// Alias for [`WHITEBOARD_ASPECT`].
pub const WHITEBOARD_ASPECT_RATIO: f32 = WHITEBOARD_ASPECT;

/// A rectangle in screen pixels (floats, so sub-pixel fits survive).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ContentRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Fit a `viewport_w` x `viewport_h` box to the largest centred rectangle
/// of ratio `aspect` (width / height) that fits inside it. A non-positive
/// or non-finite `aspect` falls back to the whiteboard 16:9; a
/// non-positive viewport dimension (or a NaN) yields an empty rect at the
/// origin, whose conversions all refuse.
pub fn fit_contain(viewport_w: f32, viewport_h: f32, aspect: f32) -> ContentRect {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        WHITEBOARD_ASPECT
    };
    if viewport_w <= 0.0 || viewport_h <= 0.0 || viewport_w.is_nan() || viewport_h.is_nan() {
        return ContentRect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        };
    }
    let (w, h) = if viewport_w / viewport_h >= aspect {
        (viewport_h * aspect, viewport_h)
    } else {
        (viewport_w, viewport_w / aspect)
    };
    ContentRect {
        x: (viewport_w - w) / 2.0,
        y: (viewport_h - h) / 2.0,
        w,
        h,
    }
}

impl ContentRect {
    /// [`fit_contain`] as an associated function, for call-site symmetry
    /// with the conversion methods below.
    pub fn fit_contain(viewport_w: f32, viewport_h: f32, aspect: f32) -> Self {
        fit_contain(viewport_w, viewport_h, aspect)
    }

    /// Fit the 16:9 whiteboard sheet into a viewport.
    pub fn whiteboard(viewport_w: f32, viewport_h: f32) -> Self {
        fit_contain(viewport_w, viewport_h, WHITEBOARD_ASPECT)
    }

    /// Right edge (`x + w`).
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge (`y + h`).
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Whether this rect has area to convert with.
    pub fn is_degenerate(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0 || !self.w.is_finite() || !self.h.is_finite()
    }

    /// Convert a screen pixel position to a normalised canvas point.
    /// Returns `None` for positions outside the rect (including the
    /// letterbox margins), for non-finite input, and for a degenerate
    /// rect. Points exactly on an edge are inside.
    pub fn screen_to_norm(&self, px: f32, py: f32) -> Option<NormPoint> {
        if self.is_degenerate() || !px.is_finite() || !py.is_finite() {
            return None;
        }
        let nx = (px - self.x) / self.w;
        let ny = (py - self.y) / self.h;
        if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
            return None;
        }
        Some(NormPoint::from_f32(nx, ny))
    }

    /// Convert a normalised canvas point to screen pixels. Always
    /// succeeds; for a degenerate rect the answer is the rect origin.
    pub fn norm_to_screen(&self, p: NormPoint) -> (f32, f32) {
        let (nx, ny) = p.to_f32();
        (self.x + nx * self.w, self.y + ny * self.h)
    }
}

/// One monitor's physical pixel rectangle and its DPI scale, as the OS
/// reports them for multi-monitor screen annotation: `left`/`top` are the
/// monitor's origin in the virtual desktop (negative for a monitor left
/// of or above the primary), `width`/`height` its pixel size, and
/// `dpi_scale` the scale factor (1.0, 1.25, 1.5, ...).
///
/// Conversions are between physical pixels and canvas-normalised points,
/// so they are unaffected by the scale itself: a physical coordinate is
/// already scaled. The field is carried (and sanitised by
/// [`MonitorRect::new`]) for callers that need it.
///
/// The same physical-pixel rectangle also describes a shared window's
/// visible frame (the presenter overlay's geometry for window and
/// browser-tab shares); the type's meaning is unchanged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub dpi_scale: f32,
}

impl MonitorRect {
    /// A monitor rect with a sanitised DPI scale: a non-finite or
    /// non-positive scale becomes 1.0.
    pub fn new(left: i32, top: i32, width: u32, height: u32, dpi_scale: f32) -> Self {
        let dpi_scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
            dpi_scale
        } else {
            1.0
        };
        Self {
            left,
            top,
            width,
            height,
            dpi_scale,
        }
    }

    /// Convert a physical pixel position to a normalised canvas point.
    /// Returns `None` for positions outside the rect, mirroring
    /// [`ContentRect::screen_to_norm`]: the edges (including the right and
    /// bottom edge at `left + width` / `top + height`) are inside, and a
    /// zero-sized monitor refuses everything.
    pub fn physical_to_norm(&self, x: i32, y: i32) -> Option<NormPoint> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let nx = (f64::from(x) - f64::from(self.left)) / f64::from(self.width);
        let ny = (f64::from(y) - f64::from(self.top)) / f64::from(self.height);
        if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
            return None;
        }
        Some(NormPoint::from_f32(nx as f32, ny as f32))
    }

    /// Convert a normalised canvas point back to physical pixels,
    /// rounded to the nearest pixel. Always succeeds.
    pub fn norm_to_physical(&self, p: NormPoint) -> (i32, i32) {
        let (nx, ny) = p.to_f32();
        (
            self.left + (nx * self.width as f32).round() as i32,
            self.top + (ny * self.height as f32).round() as i32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() <= 1e-3,
            "expected {expected}, got {actual}"
        );
    }

    fn norm_close(a: (f32, f32), b: (f32, f32)) {
        assert!((a.0 - b.0).abs() <= 1e-4, "{a:?} vs {b:?}");
        assert!((a.1 - b.1).abs() <= 1e-4, "{a:?} vs {b:?}");
    }

    #[test]
    fn fit_contain_letterboxes_16_9_in_wide_viewport() {
        // 2000x1000 is wider than 16:9: height-limited, centred in x.
        let rect = fit_contain(2000.0, 1000.0, WHITEBOARD_ASPECT);
        assert_close(rect.h, 1000.0);
        assert_close(rect.w, 1000.0 * 16.0 / 9.0);
        assert_close(rect.x, (2000.0 - 1000.0 * 16.0 / 9.0) / 2.0);
        assert_close(rect.y, 0.0);
    }

    #[test]
    fn fit_contain_letterboxes_16_9_in_square_viewport() {
        // 800x800 is narrower than 16:9: width-limited, centred in y.
        let rect = ContentRect::fit_contain(800.0, 800.0, WHITEBOARD_ASPECT);
        assert_close(rect.w, 800.0);
        assert_close(rect.h, 450.0);
        assert_close(rect.x, 0.0);
        assert_close(rect.y, 175.0);
    }

    #[test]
    fn fit_contain_exact_16_9_viewport_fills_it() {
        let rect = ContentRect::whiteboard(1920.0, 1080.0);
        assert_close(rect.x, 0.0);
        assert_close(rect.y, 0.0);
        assert_close(rect.w, 1920.0);
        assert_close(rect.h, 1080.0);
        // Degenerate viewports refuse everything downstream.
        let empty = fit_contain(0.0, 100.0, WHITEBOARD_ASPECT);
        assert!(empty.is_degenerate());
        assert_eq!(empty.screen_to_norm(0.0, 0.0), None);
    }

    #[test]
    fn screen_to_norm_outside_rect_is_none_inside_is_some() {
        let rect = ContentRect::whiteboard(800.0, 800.0);
        // Left margin is zero here; above and below are letterbox bars.
        assert_eq!(rect.screen_to_norm(400.0, 174.0), None);
        assert_eq!(rect.screen_to_norm(400.0, 626.0), None);
        assert_eq!(rect.screen_to_norm(-1.0, 400.0), None);
        assert_eq!(rect.screen_to_norm(801.0, 400.0), None);
        assert_eq!(rect.screen_to_norm(f32::NAN, 400.0), None);
        let centre = rect.screen_to_norm(400.0, 400.0).expect("centre is inside");
        norm_close(centre.to_f32(), (0.5, 0.5));
        // Edges are inside.
        assert!(rect.screen_to_norm(rect.x, rect.y).is_some());
        assert!(rect.screen_to_norm(rect.right(), rect.bottom()).is_some());
    }

    #[test]
    fn norm_screen_round_trip() {
        let rect = ContentRect::whiteboard(2000.0, 1000.0);
        for (nx, ny) in [
            (0.0f32, 0.0f32),
            (0.5, 0.5),
            (1.0, 1.0),
            (0.25, 0.75),
            (0.123, 0.876),
        ] {
            let p = NormPoint::from_f32(nx, ny);
            let (sx, sy) = rect.norm_to_screen(p);
            let back = rect.screen_to_norm(sx, sy).expect("round trip inside");
            norm_close(back.to_f32(), p.to_f32());
            // And the long way round from a pixel agrees too.
            let (bx, by) = rect.norm_to_screen(back);
            assert_close(bx, sx);
            assert_close(by, sy);
        }
    }

    #[test]
    fn fit_contain_honours_arbitrary_aspects() {
        // A square viewport: the fitted rect is width-limited above 1:1
        // and height-limited below it.
        let cases: [(f32, f32, f32); 5] = [
            (16.0 / 9.0, 1000.0, 562.5),
            (16.0 / 10.0, 1000.0, 625.0),
            (21.0 / 9.0, 1000.0, 9000.0 / 21.0),
            (4.0 / 3.0, 1000.0, 750.0),
            (9.0 / 16.0, 562.5, 1000.0),
        ];
        for (aspect, expected_w, expected_h) in cases {
            let rect = fit_contain(1000.0, 1000.0, aspect);
            assert_close(rect.w, expected_w);
            assert_close(rect.h, expected_h);
            assert_close(rect.x, (1000.0 - expected_w) / 2.0);
            assert_close(rect.y, (1000.0 - expected_h) / 2.0);
        }
    }

    #[test]
    fn fit_contain_falls_back_to_16_9_for_a_bad_aspect() {
        let reference = fit_contain(800.0, 800.0, WHITEBOARD_ASPECT);
        for bad in [0.0f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let rect = fit_contain(800.0, 800.0, bad);
            assert_close(rect.w, reference.w);
            assert_close(rect.h, reference.h);
            assert_close(rect.x, reference.x);
            assert_close(rect.y, reference.y);
        }
    }

    #[test]
    fn monitor_rect_round_trips_with_negative_origin_at_every_dpi() {
        for dpi in [1.0f32, 1.25, 1.5] {
            let monitor = MonitorRect::new(-1920, -200, 1920, 1080, dpi);
            assert_eq!(monitor.dpi_scale, dpi);
            // Corners map to the unit square exactly.
            assert_eq!(
                monitor.physical_to_norm(-1920, -200),
                Some(NormPoint { x: 0, y: 0 })
            );
            assert_eq!(
                monitor.physical_to_norm(0, 880),
                Some(NormPoint { x: 65535, y: 65535 })
            );
            // Sub-pixel round trip: quantisation costs at most one pixel.
            for (x, y) in [(-1920, -200), (-1000, 300), (0, 880), (-1, -1)] {
                let p = monitor.physical_to_norm(x, y).expect("inside the rect");
                let (bx, by) = monitor.norm_to_physical(p);
                assert!((bx - x).abs() <= 1, "x {x} -> {bx}");
                assert!((by - y).abs() <= 1, "y {y} -> {by}");
            }
            // Outside is None; the edges themselves are inside.
            assert_eq!(monitor.physical_to_norm(-1921, 0), None);
            assert_eq!(monitor.physical_to_norm(0, -201), None);
            assert_eq!(monitor.physical_to_norm(1, 0), None);
            assert_eq!(monitor.physical_to_norm(0, 881), None);
            assert!(monitor.physical_to_norm(-1920, -200).is_some());
            assert!(monitor.physical_to_norm(0, 880).is_some());
        }
        // A zero-sized monitor refuses input and maps output to its origin.
        let empty = MonitorRect::new(5, 5, 0, 0, 1.0);
        assert_eq!(empty.physical_to_norm(5, 5), None);
        assert_eq!(
            empty.norm_to_physical(NormPoint { x: 65535, y: 65535 }),
            (5, 5)
        );
    }

    #[test]
    fn monitor_rect_sanitises_dpi_scale() {
        for bad in [0.0f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(MonitorRect::new(0, 0, 100, 100, bad).dpi_scale, 1.0);
        }
        assert_eq!(MonitorRect::new(0, 0, 100, 100, 1.25).dpi_scale, 1.25);
    }
}
