//! Stroke stream filtering and commit-time simplification.
//!
//! Raw pointer samples arrive far denser than a canvas needs, so a live
//! stroke passes through [`StrokeFilter`] first: a sample within
//! [`MIN_SAMPLE_DIST`] (normalised units) of the last kept sample is
//! dropped and can never accumulate into drift. At commit time the kept
//! samples go through Ramer-Douglas-Peucker ([`rdp`]) via
//! [`simplify_commit`], which starts at [`INITIAL_EPSILON`] and backs off
//! geometrically until the stroke fits the wire limit
//! ([`MAX_STROKE_POINTS`]). Every step is pure and deterministic: the same
//! input points always produce the same output points.

use openroom_proto::canvas::{MAX_STROKE_POINTS, NormPoint};

/// Minimum distance, in normalised units, between two kept live samples.
pub const MIN_SAMPLE_DIST: f32 = 0.0015;
/// First Ramer-Douglas-Peucker epsilon tried by [`simplify_commit`].
pub const INITIAL_EPSILON: f32 = 0.0012;

const EPSILON_GROWTH: f32 = 1.5;
const MAX_BACKOFF_STEPS: usize = 80;

type Pt = (f32, f32);

fn distance(a: Pt, b: Pt) -> f32 {
    let dx = a.0 - b.0;
    let dy = a.1 - b.1;
    (dx * dx + dy * dy).sqrt()
}

/// Streaming sample filter for one in-flight stroke. Feed every raw
/// sample; keep the `Some` values. The first sample is always kept, and a
/// kept sample becomes the reference the next sample is measured against,
/// so a slow drag still emits points at roughly [`MIN_SAMPLE_DIST`]
/// spacing rather than being starved by many tiny steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrokeFilter {
    last_kept: Option<NormPoint>,
}

impl StrokeFilter {
    /// A filter with nothing kept yet; the next sample is always kept.
    pub fn new() -> Self {
        Self { last_kept: None }
    }

    /// Forget the last kept sample. The next fed sample is kept as a new
    /// first sample. Use at the start of a new stroke.
    pub fn reset(&mut self) {
        self.last_kept = None;
    }

    /// The most recently kept sample, if any.
    pub fn last_kept(&self) -> Option<NormPoint> {
        self.last_kept
    }

    /// Offer one raw sample. Returns `Some(p)` when the sample is kept
    /// (it becomes the new reference) and `None` when it is closer than
    /// [`MIN_SAMPLE_DIST`] to the last kept sample.
    pub fn feed(&mut self, p: NormPoint) -> Option<NormPoint> {
        match self.last_kept {
            None => {
                self.last_kept = Some(p);
                Some(p)
            }
            Some(last) => {
                if distance(p.to_f32(), last.to_f32()) >= MIN_SAMPLE_DIST {
                    self.last_kept = Some(p);
                    Some(p)
                } else {
                    None
                }
            }
        }
    }
}

/// Ramer-Douglas-Peucker polyline simplification over normalised points.
///
/// Endpoints are always preserved. An explicit work stack replaces the
/// usual recursion, so a pathological input cannot overflow the call
/// stack. Distances are perpendicular distances to the chord line in
/// normalised `(x, y)` space; a degenerate chord (both ends at the same
/// point) falls back to plain point distance. A NaN or negative
/// `epsilon` behaves as `0.0` (keep every point that is not exactly on
/// its chord); an infinite epsilon keeps only the endpoints.
pub fn rdp(points: &[NormPoint], epsilon: f32) -> Vec<NormPoint> {
    if points.len() <= 2 {
        return points.to_vec();
    }
    let eps = if epsilon.is_nan() || epsilon < 0.0 {
        0.0
    } else {
        epsilon
    };
    let floats: Vec<Pt> = points.iter().map(|p| p.to_f32()).collect();
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack: Vec<(usize, usize)> = vec![(0, points.len() - 1)];
    while let Some((first, last)) = stack.pop() {
        if last <= first + 1 {
            continue;
        }
        let a = floats[first];
        let b = floats[last];
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let seg_len2 = dx * dx + dy * dy;
        let mut max_d = -1.0f32;
        let mut max_i = first;
        for (offset, &p) in floats[(first + 1)..last].iter().enumerate() {
            let i = first + 1 + offset;
            let d = if seg_len2 <= f32::EPSILON {
                distance(p, a)
            } else {
                (dx * (p.1 - a.1) - dy * (p.0 - a.0)).abs() / seg_len2.sqrt()
            };
            if d > max_d {
                max_d = d;
                max_i = i;
            }
        }
        if max_d > eps {
            keep[max_i] = true;
            stack.push((first, max_i));
            stack.push((max_i, last));
        }
    }
    points
        .iter()
        .zip(keep.iter())
        .filter(|(_, kept)| **kept)
        .map(|(p, _)| *p)
        .collect()
}

/// Simplify a finished stroke for commit. Runs [`rdp`] starting at
/// [`INITIAL_EPSILON`] and multiplies the epsilon by 1.5 after each pass
/// until the result fits [`MAX_STROKE_POINTS`]; the endpoints survive
/// every pass. A one-point input (a dot) stays one point, and a two-point
/// input stays two points, regardless of epsilon.
pub fn simplify_commit(points: &[NormPoint]) -> Vec<NormPoint> {
    if points.len() <= 1 {
        return points.to_vec();
    }
    let mut eps = INITIAL_EPSILON;
    let mut out = rdp(points, eps);
    let mut steps = 0usize;
    while out.len() > MAX_STROKE_POINTS && steps < MAX_BACKOFF_STEPS {
        eps *= EPSILON_GROWTH;
        out = rdp(points, eps);
        steps += 1;
    }
    if out.len() > MAX_STROKE_POINTS {
        // Defensive only: the backoff above grows epsilon past every
        // possible chord distance long before the step cap, so this is
        // unreachable in practice. The wire cap is absolute, though, so
        // collapse to the endpoints rather than emit an illegal stroke.
        out = vec![points[0], points[points.len() - 1]];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, y: f32) -> NormPoint {
        NormPoint::from_f32(x, y)
    }

    fn point_to_segment(p: Pt, a: Pt, b: Pt) -> f32 {
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len2 = dx * dx + dy * dy;
        if len2 <= f32::EPSILON {
            return distance(p, a);
        }
        let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
        distance(p, (a.0 + t * dx, a.1 + t * dy))
    }

    fn distance_to_polyline(p: Pt, line: &[NormPoint]) -> f32 {
        let floats: Vec<Pt> = line.iter().map(|q| q.to_f32()).collect();
        if floats.len() == 1 {
            return distance(p, floats[0]);
        }
        floats
            .windows(2)
            .map(|w| point_to_segment(p, w[0], w[1]))
            .fold(f32::INFINITY, f32::min)
    }

    #[test]
    fn filter_keeps_first_and_drops_close_samples() {
        let mut filter = StrokeFilter::new();
        let first = pt(0.500, 0.500);
        assert_eq!(filter.feed(first), Some(first));
        // 0.0005 away in x: closer than MIN_SAMPLE_DIST, dropped, and the
        // reference does not move.
        assert_eq!(filter.feed(pt(0.5005, 0.500)), None);
        assert_eq!(filter.last_kept(), Some(first));
        // Still measured from the first kept sample: 0.0012 away drops,
        // 0.0020 away keeps and becomes the new reference.
        assert_eq!(filter.feed(pt(0.5012, 0.500)), None);
        let kept = pt(0.5020, 0.500);
        assert_eq!(filter.feed(kept), Some(kept));
        assert_eq!(filter.last_kept(), Some(kept));
        // Reset makes the next sample a fresh first sample.
        filter.reset();
        let fresh = pt(0.5021, 0.500);
        assert_eq!(filter.feed(fresh), Some(fresh));
    }

    #[test]
    fn rdp_reduces_smooth_curve_and_preserves_endpoints_and_shape() {
        let epsilon = 0.005;
        let points: Vec<NormPoint> = (0..1000)
            .map(|i| {
                let x = i as f32 / 999.0;
                pt(x, 0.5 + 0.25 * (x * 12.566_37).sin())
            })
            .collect();
        let out = rdp(&points, epsilon);
        assert!(out.len() < points.len(), "got {}", out.len());
        assert!(out.len() >= 5, "curve collapsed too far: {}", out.len());
        assert_eq!(out.first(), points.first());
        assert_eq!(out.last(), points.last());
        // Every original sample lies within (epsilon plus quantisation
        // slack) of the simplified polyline: the shape survived.
        for p in &points {
            let d = distance_to_polyline(p.to_f32(), &out);
            assert!(d <= epsilon * 2.0 + 0.002, "point {p:?} is {d} away");
        }
    }

    #[test]
    fn rdp_collapses_collinear_points_to_endpoints() {
        let points: Vec<NormPoint> = (0..50)
            .map(|i| pt(i as f32 / 49.0, 0.25 + 0.5 * (i as f32 / 49.0)))
            .collect();
        let out = rdp(&points, 0.0012);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], points[0]);
        assert_eq!(out[1], points[49]);
        // Degenerate sizes pass through untouched.
        assert_eq!(rdp(&points[..1], 0.0012), points[..1].to_vec());
        assert_eq!(rdp(&points[..2], 0.0012), points[..2].to_vec());
        assert!(rdp(&[], 0.0012).is_empty());
    }

    #[test]
    fn simplify_commit_spiral_5000_points_fits_max() {
        let points: Vec<NormPoint> = (0..5000)
            .map(|i| {
                let fi = i as f32;
                let theta = fi * 0.02;
                let r = 0.01 + fi * 0.00008;
                pt(0.5 + r * theta.cos(), 0.5 + r * theta.sin())
            })
            .collect();
        let out = simplify_commit(&points);
        assert!(out.len() <= MAX_STROKE_POINTS, "got {}", out.len());
        assert!(out.len() >= 2);
        assert_eq!(out.first(), points.first());
        assert_eq!(out.last(), points.last());
    }

    #[test]
    fn simplify_commit_single_point_stays_single_dot() {
        let dot = vec![pt(0.3, 0.7)];
        assert_eq!(simplify_commit(&dot), dot);
        let two = vec![pt(0.1, 0.1), pt(0.9, 0.9)];
        assert_eq!(simplify_commit(&two), two);
        assert!(simplify_commit(&[]).is_empty());
    }
}
