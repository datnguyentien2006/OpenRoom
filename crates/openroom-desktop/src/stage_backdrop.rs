//! The Stage's brushed liquid-metal backdrop.
//!
//! The reference prototype paints `.stage-wrap` as two corner glows, a
//! `115deg` repeating micro-brush (2 px on, 5 px off) and a slow drifting
//! specular layer (`liquidDrift`, 26 s alternate) over the stage colour. This
//! module draws that natively with iced's canvas: real geometry (stroke lines,
//! concentric glow fills), no HTML, no CSS, no browser engine.
//!
//! It is a *layer*, not a widget with state: it never captures pointer input,
//! so every control above it keeps its clicks.

use iced::mouse;
use iced::widget::canvas;
use iced::{Color, Point, Rectangle, Size};

use crate::app::Message;
use crate::theme::{Tokens, color, color4};

/// The prototype's brush angle, band rhythm and drift period.
pub const BRUSH_ANGLE_DEG: f32 = 115.0;
pub const BRUSH_PERIOD: f32 = 7.0;
pub const BRUSH_BAND: f32 = 2.0;
pub const DRIFT_PERIOD_MS: u64 = 26_000;
/// The drift's maximum travel, the prototype's `translate(6%, 4%)`.
pub const DRIFT_X: f32 = 0.06;
pub const DRIFT_Y: f32 = 0.04;
/// How many concentric rings approximate one radial glow.
const GLOW_RINGS: usize = 18;

/// The brush line's alpha: a shimmer on the metal, not a grey wash. The light
/// stage is near-white paper, so anything heavier reads as a dirty tint rather
/// than a brushed surface.
const BRUSH_ALPHA: f32 = 0.025;

/// One glow ring's share of the token's alpha. The rings sum to a soft corner
/// bloom, so this is what keeps the sum a whisper - the light stage's glow is
/// white on white, and the dark one keeps its sheen without a visible blob.
const GLOW_RING_ALPHA: f32 = 0.006;

/// The backdrop layer: the tokens it paints with and the clock that phases
/// its drift. Rebuilt every frame, like every iced view.
pub struct StageBackdrop {
    pub tokens: Tokens,
    pub now_ms: u64,
}

impl canvas::Program<Message> for StageBackdrop {
    type State = ();

    fn update(
        &self,
        _state: &mut Self::State,
        _event: &canvas::Event,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        // A pure backdrop: it never takes an event, so clicks fall through to
        // the tiles and controls above it.
        None
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        paint(&mut frame, bounds.size(), self.tokens, self.now_ms);
        vec![frame.into_geometry()]
    }
}

/// Paint the whole backdrop into `frame`. Split from the program so the
/// geometry helpers below are testable without a renderer.
pub fn paint(frame: &mut canvas::Frame, size: Size, tokens: Tokens, now_ms: u64) {
    frame.fill_rectangle(Point::ORIGIN, size, color(tokens.stage));

    let brush = Color::from_rgba(128.0 / 255.0, 128.0 / 255.0, 140.0 / 255.0, BRUSH_ALPHA);
    for (start, end) in brush_bands(size) {
        let path = canvas::Path::new(|p| {
            p.move_to(start);
            p.line_to(end);
        });
        frame.stroke(
            &path,
            canvas::Stroke::default()
                .with_color(brush)
                .with_width(BRUSH_BAND),
        );
    }

    let (dx, dy) = drift_offset(size, now_ms);
    let reach = size.width.max(size.height);
    glow(
        frame,
        Point::new(size.width * 0.18 + dx, size.height * 0.08 + dy),
        reach * 0.50,
        color4(tokens.glow),
    );
    glow(
        frame,
        Point::new(size.width * 0.90 - dx, size.height * 0.92 - dy),
        reach * 0.45,
        color4(tokens.glow),
    );
}

/// The parallel brush lines covering `size`: one line every
/// [`BRUSH_PERIOD`] px along the normal of the [`BRUSH_ANGLE_DEG`] direction,
/// each long enough to cross the whole surface.
pub fn brush_bands(size: Size) -> Vec<(Point, Point)> {
    let angle = BRUSH_ANGLE_DEG.to_radians();
    let (sin, cos) = angle.sin_cos();
    let dir = Point::new(cos, sin);
    let normal = Point::new(-sin, cos);
    let center = Point::new(size.width / 2.0, size.height / 2.0);
    // Half the projection of the box on each axis: the longest chord needed.
    let reach = (size.width * dir.x.abs() + size.height * dir.y.abs()).max(1.0);

    let mut bands = Vec::new();
    let mut offset = -reach;
    while offset <= reach {
        let base = Point::new(center.x + normal.x * offset, center.y + normal.y * offset);
        bands.push((
            Point::new(base.x - dir.x * reach, base.y - dir.y * reach),
            Point::new(base.x + dir.x * reach, base.y + dir.y * reach),
        ));
        offset += BRUSH_PERIOD;
    }
    bands
}

/// The specular drift at `now_ms`: a smooth alternate between the origin and
/// the prototype's `(6%, 4%)` offset, periodic in [`DRIFT_PERIOD_MS`].
pub fn drift_offset(size: Size, now_ms: u64) -> (f32, f32) {
    let phase = (now_ms % DRIFT_PERIOD_MS) as f32 / DRIFT_PERIOD_MS as f32;
    // Triangle wave (alternate), then smoothstep so the turn-around is gentle.
    let triangle = if phase < 0.5 {
        phase * 2.0
    } else {
        (1.0 - phase) * 2.0
    };
    let eased = triangle * triangle * (3.0 - 2.0 * triangle);
    (eased * size.width * DRIFT_X, eased * size.height * DRIFT_Y)
}

/// One soft radial glow, approximated by concentric fills: large and faint at
/// the rim, small and denser at the centre.
fn glow(frame: &mut canvas::Frame, center: Point, radius: f32, rgba: Color) {
    if radius <= 0.0 {
        return;
    }
    for ring in 0..GLOW_RINGS {
        let f = ring as f32 / GLOW_RINGS as f32;
        let r = radius * (1.0 - f);
        let alpha = rgba.a * GLOW_RING_ALPHA * (0.2 + f);
        frame.fill(
            &canvas::Path::circle(center, r.max(0.5)),
            Color { a: alpha, ..rgba },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brush_bands_cover_the_surface_at_the_prototype_rhythm() {
        let size = Size::new(640.0, 360.0);
        let bands = brush_bands(size);
        assert!(bands.len() > 100, "too few bands: {}", bands.len());
        // Consecutive lines are one brush period apart along the normal.
        let angle = BRUSH_ANGLE_DEG.to_radians();
        let normal = Point::new(-angle.sin(), angle.cos());
        let (a, b) = (bands[0].0, bands[1].0);
        let gap = ((b.x - a.x) * normal.x + (b.y - a.y) * normal.y).abs();
        assert!((gap - BRUSH_PERIOD).abs() < 1e-3, "band gap {gap}");
        // Enough bands cross the box that no strip of it is left unbrushed.
        let crossing = bands
            .iter()
            .filter(|(start, end)| {
                let mid = Point::new((start.x + end.x) / 2.0, (start.y + end.y) / 2.0);
                mid.x >= 0.0 && mid.x <= size.width && mid.y >= 0.0 && mid.y <= size.height
            })
            .count();
        assert!(
            crossing as f32 >= size.height / BRUSH_PERIOD,
            "only {crossing} bands cross the surface"
        );
    }

    #[test]
    fn the_backdrop_is_a_whisper_not_a_grey_wash() {
        // The light stage is white paper and must stay white: the brush is a
        // shimmer and the corner glows only keep it from being flat. A value
        // back at the old 0.05 / 0.020 reads as a dirty grey tint, which is
        // the defect this pins.
        // Compile-time pins: a constant back at the old wash fails the build,
        // with the same force a runtime assert would have (clippy rightly
        // refuses a runtime assert on two constants).
        const _: () = assert!(BRUSH_ALPHA <= 0.03);
        const _: () = assert!(GLOW_RING_ALPHA <= 0.01);
    }

    #[test]
    fn the_drift_is_periodic_bounded_and_starts_at_rest() {
        let size = Size::new(1000.0, 500.0);
        assert_eq!(drift_offset(size, 0), (0.0, 0.0));
        // A full period is a full cycle.
        let (x, y) = drift_offset(size, DRIFT_PERIOD_MS);
        assert!(x.abs() < 1e-3 && y.abs() < 1e-3, "not periodic: {x} {y}");
        // The peak stays the prototype's 6% / 4%.
        let (px, py) = drift_offset(size, DRIFT_PERIOD_MS / 2);
        assert!(px <= size.width * DRIFT_X + 1e-3);
        assert!(py <= size.height * DRIFT_Y + 1e-3);
        assert!(px > 0.0 && py > 0.0);
    }
}
