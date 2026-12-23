//! The lobby's liquid-mercury backdrop.
//!
//! The reference prototype floats a soft chrome orb behind the welcome and
//! pre-join cards (`--mercury`, `opacity: .55`, slow SMIL drift). This is the
//! native Rust equivalent: three overlapping lobes with a shaded rim and a
//! specular highlight, drawn with iced's canvas and drifting on the app clock.
//! It is purely decorative and never captures pointer input.

use iced::mouse;
use iced::widget::canvas;
use iced::{Color, Point, Rectangle, Size, Vector};

use crate::app::Message;
use crate::theme::{Mode, Tokens};

/// The whole orb's opacity, the prototype's `.mercury { opacity: .55 }`.
pub const ORB_OPACITY: f32 = 0.55;

/// The lobby orb layer: theme colours and the clock that phases the drift.
pub struct MercuryOrb {
    pub tokens: Tokens,
    pub now_ms: u64,
}

impl canvas::Program<Message> for MercuryOrb {
    type State = ();

    fn update(
        &self,
        _state: &mut Self::State,
        _event: &canvas::Event,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        // Decorative: never takes an event, so every card above stays live.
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

/// The orb as a full-size Stack layer, ready to sit under a lobby screen. It
/// drifts with the app clock: any repaint (typing, a camera frame on the
/// pre-join) advances it, with no dedicated animation ticker.
pub fn mercury_layer<'a>(tokens: Tokens) -> iced::Element<'a, Message> {
    canvas::Canvas::new(MercuryOrb {
        tokens,
        now_ms: orb_now_ms(),
    })
    .width(iced::Length::Fill)
    .height(iced::Length::Fill)
    .into()
}

/// The orb's clock. A test build pins it, so the same view rendered twice is
/// byte-identical (the pixel determinism test); the running app drifts with
/// the real clock.
#[cfg(test)]
fn orb_now_ms() -> u64 {
    0
}

#[cfg(not(test))]
fn orb_now_ms() -> u64 {
    crate::app::reaction_now_ms()
}

/// The three lobe centres and radii at `now_ms`: a slow, bounded drift around
/// the surface's middle. Pure, so the motion is testable without a renderer.
pub fn lobe_centers(size: Size, now_ms: u64) -> [(Point, f32); 3] {
    let span = size.width.min(size.height).max(1.0);
    let t = now_ms as f32 / 1000.0;
    let mid = Point::new(size.width * 0.5, size.height * 0.46);
    [
        (
            mid + Vector::new(t.sin() * span * 0.10, (t * 0.7).cos() * span * 0.07),
            span * 0.34,
        ),
        (
            mid + Vector::new(
                (t * 0.8 + 2.0).cos() * span * 0.16,
                (t * 0.6 + 1.0).sin() * span * 0.10,
            ),
            span * 0.26,
        ),
        (
            mid + Vector::new(
                (t * 0.5 + 4.0).sin() * span * 0.20,
                (t * 0.9 + 2.0).cos() * span * 0.13,
            ),
            span * 0.19,
        ),
    ]
}

/// Paint the orb. Split from the program so the shading is one readable pass.
pub fn paint(frame: &mut canvas::Frame, size: Size, tokens: Tokens, now_ms: u64) {
    for (center, radius) in lobe_centers(size, now_ms) {
        draw_lobe(frame, center, radius, tokens);
    }
}

/// The orb's inks for a mode: body, rim, specular, and the scale every alpha
/// is multiplied by.
///
/// The light lobby is white paper, so its orb is a white sheen with only a
/// faint silver rim and a small scale - a grey body there read as dirty rings,
/// not mercury. At night the chrome body is the point and keeps its full
/// weight.
fn orb_inks(mode: Mode) -> (Color, Color, Color, f32) {
    match mode {
        Mode::Light => (
            Color::from_rgb(0.84, 0.84, 0.88),
            Color::from_rgb(0.70, 0.70, 0.76),
            Color::WHITE,
            0.30,
        ),
        Mode::Dark => (
            Color::from_rgb(0.12, 0.12, 0.15),
            Color::from_rgb(0.60, 0.60, 0.68),
            Color::WHITE,
            1.0,
        ),
    }
}

fn draw_lobe(frame: &mut canvas::Frame, center: Point, radius: f32, tokens: Tokens) {
    let (body, rim, specular, ink) = orb_inks(tokens.mode);

    // The body: many low-alpha concentric fills whose sum is a smooth sphere
    // shading (a few coarse rings read as banding, not mercury). The profile
    // is darkest at the silhouette and lifts toward the middle.
    const STEPS: usize = 48;
    for step in 0..STEPS {
        let f = step as f32 / STEPS as f32;
        let r = (radius * (1.0 - f)).max(0.5);
        let lift = (f * std::f32::consts::PI).sin();
        frame.fill(
            &canvas::Path::circle(center, r),
            Color {
                a: (0.010 + 0.006 * lift) * ORB_OPACITY * ink,
                ..body
            },
        );
    }
    // The shaded underside: a soft crescent of the rim ink at the lower right.
    let shade = Point::new(center.x + radius * 0.22, center.y + radius * 0.26);
    for step in 0..24 {
        let f = step as f32 / 24.0;
        let r = (radius * 0.55 * (1.0 - f)).max(1.0);
        frame.fill(
            &canvas::Path::circle(shade, r),
            Color {
                a: 0.006 * (1.0 - f) * ORB_OPACITY * ink,
                ..rim
            },
        );
    }
    // The specular: the same trick toward the upper-left, brightest in the
    // middle of the highlight.
    let highlight = Point::new(center.x - radius * 0.28, center.y - radius * 0.32);
    for step in 0..24 {
        let f = step as f32 / 24.0;
        let r = (radius * 0.40 * (1.0 - f)).max(1.0);
        frame.fill(
            &canvas::Path::circle(highlight, r),
            Color {
                a: 0.008 * (1.0 - f) * ORB_OPACITY * ink,
                ..specular
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lobes_drift_within_the_surface() {
        let size = Size::new(800.0, 600.0);
        for now in [0, 1_000, 7_500, 26_000, 123_456] {
            for (center, radius) in lobe_centers(size, now) {
                assert!(radius > 0.0);
                assert!(
                    center.x >= 0.0
                        && center.x <= size.width
                        && center.y >= 0.0
                        && center.y <= size.height,
                    "a lobe left the surface at {now} ms: {center:?}"
                );
            }
        }
    }

    #[test]
    fn the_light_orb_is_much_fainter_than_the_dark_one() {
        // The light lobby must stay white: the orb is a sheen, not a grey disc.
        let (body, _rim, _spec, ink) = orb_inks(Mode::Light);
        let (_dbody, _drim, _dspec, dark_ink) = orb_inks(Mode::Dark);
        assert!(
            body.r > 0.8 && body.g > 0.8 && body.b > 0.8,
            "the light orb's body is not near-white: {body:?}"
        );
        assert!(
            ink * 2.0 <= dark_ink,
            "the light orb is not much fainter than the dark one: {ink} vs {dark_ink}"
        );
    }

    #[test]
    fn the_drift_changes_over_time_and_the_lobes_stay_ordered() {
        let size = Size::new(800.0, 600.0);
        let a = lobe_centers(size, 0);
        let b = lobe_centers(size, 4_000);
        assert_ne!(a[0].0, b[0].0, "the orb did not move");
        // Big lobe first: the mass reads from the inside out.
        assert!(a[0].1 > a[1].1 && a[1].1 > a[2].1);
    }
}
