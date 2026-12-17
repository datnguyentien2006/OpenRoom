//! Eraser hit testing against one committed object.
//!
//! [`hit`] answers whether a normalised point touches an object at the
//! given eraser radius. Distances are computed in aspect-corrected space
//! (`x * 16/9`, `y` unchanged) so one radius means the same physical
//! distance in both axes on a 16:9 sheet: a point 0.004 right of a vertical
//! line is *farther* than a point 0.004 below a horizontal one. Every
//! object first faces an AABB reject (expanded by the hit threshold), so
//! far-away objects cost one rectangle comparison.
//!
//! Stroke thresholds follow the wire's width unit: `width_norm` is
//! `width_bp / 10_000.0` and the threshold is
//! `max(eraser_radius, width_norm / 2)`. Rectangles hit on their four
//! edges only — the interior is a miss, matching what an eraser user
//! sees. Text hits inside its estimated bounding box (`pos` is the
//! top-left corner, height one `font_size_bp / 10_000` per line, width
//! about `0.6` of the font size per character), expanded by the eraser
//! radius.

use openroom_proto::canvas::{CanvasObjectData, NormPoint, StrokeStyle};

use super::content::WHITEBOARD_ASPECT;

type Pt = (f32, f32);

/// A stroke width in normalised units: `width_bp / 10_000.0`.
pub fn stroke_width_norm(style: StrokeStyle) -> f32 {
    f32::from(style.width_bp) / 10_000.0
}

fn corrected(p: NormPoint) -> Pt {
    let (x, y) = p.to_f32();
    (x * WHITEBOARD_ASPECT, y)
}

fn sanitise_radius(r: f32) -> f32 {
    if r.is_nan() || r < 0.0 { 0.0 } else { r }
}

fn threshold(radius: f32, style: StrokeStyle) -> f32 {
    radius.max(stroke_width_norm(style) / 2.0)
}

fn point_distance(p: Pt, q: Pt) -> f32 {
    let dx = p.0 - q.0;
    let dy = p.1 - q.1;
    (dx * dx + dy * dy).sqrt()
}

fn segment_distance(p: Pt, a: Pt, b: Pt) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len2 = dx * dx + dy * dy;
    if len2 <= f32::EPSILON {
        return point_distance(p, a);
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    point_distance(p, (a.0 + t * dx, a.1 + t * dy))
}

/// True when `p` is certainly farther than `expand` from every point in
/// `pts` (the AABB of the object, grown by `expand`, does not contain it).
fn outside_expanded_aabb(p: Pt, pts: &[Pt], expand: f32) -> bool {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for q in pts {
        min_x = min_x.min(q.0);
        min_y = min_y.min(q.1);
        max_x = max_x.max(q.0);
        max_y = max_y.max(q.1);
    }
    p.0 < min_x - expand || p.0 > max_x + expand || p.1 < min_y - expand || p.1 > max_y + expand
}

/// Arrowhead wing tips for the corrected-space shaft `start -> end`:
/// the two points where the wings meet the tip's back-skew. Wings aim
/// 30 degrees back from the tip direction (150 degrees from the shaft
/// direction) and run for about 18% of the shaft length, never shorter
/// than a stroke-and-a-half, never more than 45% of the shaft. The
/// rasteriser in [`super::export`] draws the same head.
pub(crate) fn arrowhead_wings(start: Pt, end: Pt, width_norm: f32) -> (Pt, Pt) {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= f32::EPSILON {
        return (end, end);
    }
    let u = (dx / len, dy / len);
    let n = (-u.1, u.0);
    let wing_len = if len < width_norm * 2.0 {
        len * 0.45
    } else {
        (len * 0.18).max(width_norm * 1.5).min(len * 0.45)
    };
    const COS30: f32 = 0.866_025_4;
    const SIN30: f32 = 0.5;
    let back = (-COS30 * u.0, -COS30 * u.1);
    (
        (
            end.0 + wing_len * (back.0 + SIN30 * n.0),
            end.1 + wing_len * (back.1 + SIN30 * n.1),
        ),
        (
            end.0 + wing_len * (back.0 - SIN30 * n.0),
            end.1 + wing_len * (back.1 - SIN30 * n.1),
        ),
    )
}

fn segments_hit(p: Pt, segments: &[(Pt, Pt)], thr: f32) -> bool {
    segments
        .iter()
        .any(|(a, b)| segment_distance(p, *a, *b) <= thr)
}

/// Whether normalised point `p` touches `object` with an eraser of the
/// given normalised radius. A negative or NaN radius behaves as zero.
pub fn hit(object: &CanvasObjectData, p: NormPoint, eraser_radius_norm: f32) -> bool {
    let radius = sanitise_radius(eraser_radius_norm);
    let pc = corrected(p);
    match object {
        CanvasObjectData::Freehand { style, points, .. } => {
            if points.is_empty() {
                return false;
            }
            let thr = threshold(radius, *style);
            let pts: Vec<Pt> = points.iter().map(|q| corrected(*q)).collect();
            if outside_expanded_aabb(pc, &pts, thr) {
                return false;
            }
            if pts.len() == 1 {
                return point_distance(pc, pts[0]) <= thr;
            }
            pts.windows(2)
                .any(|w| segment_distance(pc, w[0], w[1]) <= thr)
        }
        CanvasObjectData::Arrow { style, start, end } => {
            let thr = threshold(radius, *style);
            let s = corrected(*start);
            let e = corrected(*end);
            let (w1, w2) = arrowhead_wings(s, e, stroke_width_norm(*style));
            let bounds = [s, e, w1, w2];
            if outside_expanded_aabb(pc, &bounds, thr) {
                return false;
            }
            if point_distance(s, e) <= f32::EPSILON {
                return point_distance(pc, e) <= thr;
            }
            segments_hit(pc, &[(s, e), (e, w1), (e, w2)], thr)
        }
        CanvasObjectData::Rect { style, min, max } => {
            let thr = threshold(radius, *style);
            let (ax, ay) = min.to_f32();
            let (bx, by) = max.to_f32();
            let x_lo = ax.min(bx) * WHITEBOARD_ASPECT;
            let x_hi = ax.max(bx) * WHITEBOARD_ASPECT;
            let y_lo = ay.min(by);
            let y_hi = ay.max(by);
            let corners = [(x_lo, y_lo), (x_hi, y_lo), (x_hi, y_hi), (x_lo, y_hi)];
            if outside_expanded_aabb(pc, &corners, thr) {
                return false;
            }
            let edges = [
                (corners[0], corners[1]),
                (corners[1], corners[2]),
                (corners[2], corners[3]),
                (corners[3], corners[0]),
            ];
            segments_hit(pc, &edges, thr)
        }
        CanvasObjectData::Text {
            font_size_bp,
            pos,
            text,
            ..
        } => {
            if text.is_empty() {
                return false;
            }
            let font_norm = f32::from(*font_size_bp) / 10_000.0;
            let max_chars = text
                .split('\n')
                .map(|line| line.chars().count())
                .max()
                .unwrap_or(0);
            if max_chars == 0 && !text.contains('\n') {
                return false;
            }
            let line_count = text.split('\n').count();
            let (ox, oy) = corrected(*pos);
            // Spec estimate, in normalised x units, then corrected.
            let width_corr = max_chars as f32 * font_norm * 0.6 * WHITEBOARD_ASPECT;
            let height_corr = line_count as f32 * font_norm;
            pc.0 >= ox - radius
                && pc.0 <= ox + width_corr + radius
                && pc.1 >= oy - radius
                && pc.1 <= oy + height_corr + radius
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_proto::canvas::ToolKind;

    fn pt(x: f32, y: f32) -> NormPoint {
        NormPoint::from_f32(x, y)
    }

    fn style(width_bp: u16) -> StrokeStyle {
        StrokeStyle {
            color_rgba: 0xFF00_00FF,
            width_bp,
        }
    }

    fn pen_line(width_bp: u16) -> CanvasObjectData {
        CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: style(width_bp),
            points: vec![pt(0.1, 0.5), pt(0.9, 0.5)],
        }
    }

    #[test]
    fn freehand_hit_on_line_miss_beside_it() {
        let obj = pen_line(15);
        assert!(hit(&obj, pt(0.5, 0.5), 0.0));
        assert!(!hit(&obj, pt(0.5, 0.51), 0.0));
        // A fat eraser reaches the same point.
        assert!(hit(&obj, pt(0.5, 0.51), 0.02));
        // A single point is a dot: hit at it, miss away from it.
        let dot = CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: style(15),
            points: vec![pt(0.5, 0.5)],
        };
        assert!(hit(&dot, pt(0.5, 0.5), 0.0));
        assert!(!hit(&dot, pt(0.52, 0.5), 0.0));
        assert!(hit(&dot, pt(0.52, 0.5), 0.05));
    }

    #[test]
    fn highlighter_width_reaches_farther_than_pen() {
        // width_bp 400 -> width_norm 0.04, half-width 0.02.
        let highlighter = CanvasObjectData::Freehand {
            tool: ToolKind::Highlighter,
            style: style(400),
            points: vec![pt(0.1, 0.5), pt(0.9, 0.5)],
        };
        let pen = pen_line(15);
        let p = pt(0.5, 0.515);
        assert!(hit(&highlighter, p, 0.0));
        assert!(!hit(&pen, p, 0.0));
    }

    #[test]
    fn aspect_correction_makes_horizontal_offsets_farther() {
        // Vertical thin line at x=0.5. Radius 0.005: a point 0.0040 right
        // in x is 0.0071 in corrected space, so it misses even though the
        // raw offset is inside the radius; 0.0025 right (0.0044 corrected)
        // hits.
        let obj = CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: style(15),
            points: vec![pt(0.5, 0.2), pt(0.5, 0.8)],
        };
        assert!(!hit(&obj, pt(0.504, 0.5), 0.005));
        assert!(hit(&obj, pt(0.5025, 0.5), 0.005));
    }

    #[test]
    fn arrow_hits_shaft_and_wing_misses_elsewhere() {
        let obj = CanvasObjectData::Arrow {
            style: style(15),
            start: pt(0.1, 0.5),
            end: pt(0.6, 0.5),
        };
        assert!(hit(&obj, pt(0.35, 0.5), 0.0));
        assert!(!hit(&obj, pt(0.35, 0.62), 0.0));
        // Wing tip, recomputed from the documented geometry in corrected
        // space: shaft 0.5 in x -> 0.888 corrected, wing 18% of that,
        // 30 degrees back from horizontal. Convert back to norm x.
        let shaft_corr = 0.5 * WHITEBOARD_ASPECT;
        let wing = shaft_corr * 0.18;
        let tip_x_corr = 0.6 * WHITEBOARD_ASPECT - wing * 0.866_025_4;
        let tip_y = 0.5 + wing * 0.5;
        let tip = pt(tip_x_corr / WHITEBOARD_ASPECT, tip_y);
        assert!(hit(&obj, tip, 0.002));
    }

    #[test]
    fn rect_hits_edges_and_corners_but_not_interior() {
        let obj = CanvasObjectData::Rect {
            style: style(15),
            min: pt(0.2, 0.2),
            max: pt(0.8, 0.8),
        };
        assert!(hit(&obj, pt(0.5, 0.2), 0.0), "top edge");
        assert!(hit(&obj, pt(0.2, 0.5), 0.0), "left edge");
        assert!(hit(&obj, pt(0.8, 0.8), 0.0), "corner");
        assert!(!hit(&obj, pt(0.5, 0.5), 0.0), "empty interior is a miss");
        assert!(!hit(&obj, pt(0.5, 0.19), 0.0), "just outside the top edge");
        // A fat eraser can touch the edge from inside the interior.
        assert!(hit(&obj, pt(0.5, 0.23), 0.05));
    }

    #[test]
    fn text_hits_inside_estimated_bbox_only() {
        // font 100 -> height 0.01; "ABCD" width 4*0.01*0.6 = 0.024 in x.
        let obj = CanvasObjectData::Text {
            color_rgba: 0x0000_00FF,
            font_size_bp: 100,
            pos: pt(0.1, 0.1),
            text: "ABCD".to_string(),
        };
        assert!(hit(&obj, pt(0.11, 0.105), 0.0));
        assert!(!hit(&obj, pt(0.2, 0.105), 0.0));
        assert!(!hit(&obj, pt(0.11, 0.2), 0.0));
        // Just right of the bbox: eraser radius expands the box.
        assert!(!hit(&obj, pt(0.126, 0.105), 0.0));
        assert!(hit(&obj, pt(0.126, 0.105), 0.01));
        // Two lines are twice as tall; the widest line sets the width.
        let multi = CanvasObjectData::Text {
            color_rgba: 0x0000_00FF,
            font_size_bp: 100,
            pos: pt(0.1, 0.1),
            text: "A\nBC".to_string(),
        };
        assert!(hit(&multi, pt(0.105, 0.115), 0.0), "second line");
        assert!(!hit(&multi, pt(0.105, 0.125), 0.0), "below second line");
    }
}
