//! The style functions: `theme.rs` names the tokens, this module spends them.
//!
//! Every widget style in the app is one of the functions here, and none of them
//! reads the iced `Theme` it is handed: the closure captures a [`Tokens`] value
//! (`theme::current()`), so a style depends on the design table and on nothing
//! else. That is why the functions take `Tokens` rather than `&Theme` — a
//! screen cannot reach past the tokens and a token rename is a compile error.
//!
//! Signatures match what iced's `.style(..)` methods expect, so a call site
//! reads `button(..).style(move |_, status| style::filled(t, status))`.

use iced::border::Radius;
use iced::widget::{button, checkbox, container, qr_code, text_input};
use iced::{Background, Border, Color, Shadow, Vector};

use crate::theme::{Tokens, color, size};

/// A hairline border in the design's colour.
fn hairline(t: Tokens, radius: f32) -> Border {
    Border {
        color: color(t.border),
        width: size::BORDER_HAIRLINE,
        radius: Radius::from(radius),
    }
}

/// A 1.5 px border, the weight cards, inputs and buttons use.
fn strong_border(t: Tokens, radius: f32) -> Border {
    Border {
        color: color(t.border),
        width: size::BORDER_STRONG,
        radius: Radius::from(radius),
    }
}

fn thin_shadow() -> Shadow {
    Shadow {
        color: Color::from_rgba(0.0, 0.0, 0.0, 0.05),
        offset: Vector::new(0.0, 1.0),
        blur_radius: 2.0,
    }
}

// -- surfaces ----------------------------------------------------------------

/// The page. Paints the background over the whole window so the palette's
/// `background` (which iced uses for text fallback) and the visible page agree.
pub fn page(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.bg))),
        text_color: Some(color(t.text)),
        ..container::Style::default()
    }
}

/// A card: `--surface` on a 1.5 px border, the design's large radius.
pub fn card(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface))),
        text_color: Some(color(t.text)),
        border: strong_border(t, size::RADIUS_LG),
        shadow: thin_shadow(),
        ..container::Style::default()
    }
}

/// An inset row: the credential boxes and the pre-join preview mat.
pub fn inset(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface_subtle))),
        text_color: Some(color(t.text)),
        border: hairline(t, size::RADIUS),
        ..container::Style::default()
    }
}

/// The top bar: surface with a single bottom hairline.
pub fn bar(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface))),
        text_color: Some(color(t.text)),
        border: Border {
            color: color(t.border),
            width: 0.0,
            radius: Radius::default(),
        },
        ..container::Style::default()
    }
}

/// The eyebrow pill above the hero title.
pub fn badge(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface_subtle))),
        text_color: Some(color(t.text_muted)),
        border: hairline(t, 999.0),
        ..container::Style::default()
    }
}

/// The meeting stage: black in both modes, whatever the page is.
pub fn stage(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.stage))),
        text_color: Some(color(t.on_accent)),
        ..container::Style::default()
    }
}

/// The Stage's screen surface: the share fills it edge to edge, so it carries no
/// frame. A container paints its border *before* its child, so a border here
/// would be covered by the opaque picture anyway.
pub fn tile(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.tile_bg))),
        text_color: Some(Color::WHITE),
        ..container::Style::default()
    }
}

/// One framed gallery or Stage-strip card: a slate panel a step off the black
/// canvas, with a light frame and rounded corners. The picture is inset inside
/// this frame (`screens::meeting::CARD_INSET`): the container draws its border
/// before its child, so a full-bleed shader would paint over the frame the card
/// exists to show.
pub fn gallery_card(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(card_surface(t, [0.075, 0.075, 0.085]))),
        text_color: Some(Color::WHITE),
        border: tile_frame(),
        ..container::Style::default()
    }
}

/// The card a participant with no camera picture gets: the same frame, lifted
/// further so it reads as a person rather than a dead frame.
pub fn tile_absent(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(card_surface(t, [0.13, 0.13, 0.15]))),
        text_color: Some(Color::WHITE),
        border: tile_frame(),
        ..container::Style::default()
    }
}

/// The active-speaker emphasis: the same slate card as [`gallery_card`], with its
/// frame swapped for a bright, slightly heavier ring. It is deliberately a fixed
/// light ink rather than the mode accent: the stage is black in both modes and the
/// light mode's accent is black, so an accent ring would vanish on the very
/// surface a tile sits on. The thicker border draws over the card's normal edge
/// without changing the card's box, so a room does not reflow when someone speaks.
pub fn speaking_card(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(card_surface(t, [0.075, 0.075, 0.085]))),
        text_color: Some(Color::WHITE),
        border: Border {
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.95),
            width: 2.5,
            radius: Radius::from(14.0),
        },
        ..container::Style::default()
    }
}

/// The in-meeting side drawer: the participants list and the chat transcript on
/// a subtle surface with a hairline edge, so it reads as an attached panel rather
/// than the black stage it sits beside. Sized by the caller.
pub fn drawer(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface_subtle))),
        text_color: Some(color(t.text)),
        border: hairline(t, size::RADIUS),
        ..container::Style::default()
    }
}

/// The slate a framed card sits on: the near-black tile background lifted by
/// `lift`, so a card is a distinct panel on the black Stage rather than the same
/// black as the canvas behind it.
fn card_surface(t: Tokens, lift: [f32; 3]) -> Color {
    let bg = color(t.tile_bg);
    Color {
        r: (bg.r + lift[0]).min(1.0),
        g: (bg.g + lift[1]).min(1.0),
        b: (bg.b + lift[2]).min(1.0),
        a: 1.0,
    }
}

/// The edge shared by a framed card and a camera-less card. Both card surfaces
/// are near-black and always sit on the black Stage, so the frame is a fixed
/// translucent white rather than a surface token: it has to stay legible over
/// near-black in both modes, which is what keeps two adjacent black pictures from
/// merging into one slab.
fn tile_frame() -> Border {
    Border {
        color: Color::from_rgba(1.0, 1.0, 1.0, 0.42),
        width: size::BORDER_STRONG,
        radius: Radius::from(14.0),
    }
}

/// The participant name over a video tile: white ink on a translucent dark pill.
/// It sits on the picture, not on a surface token, so it is the same pill in both
/// modes; the pill's fill is what keeps the ink legible on a bright frame.
pub fn name_pill(_t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.55))),
        text_color: Some(Color::WHITE),
        border: Border::default().rounded(size::RADIUS_SM),
        ..container::Style::default()
    }
}

/// The dock's own ink: a light grey that reads on the translucent dark bar in
/// both themes. The bar is dark regardless of the mode, so a sentence painted on
/// it must use this and not `tokens.text` (black in the light mode), which would
/// be dark text on the dark bar.
pub const DOCK_INK: [u8; 3] = [0xf2, 0xf2, 0xf3];

/// The floating meeting dock.
pub fn dock(_t: Tokens) -> container::Style {
    container::Style {
        text_color: Some(color(DOCK_INK)),
        background: Some(Background::Color(Color::from_rgba(0.07, 0.07, 0.08, 0.85))),
        border: Border {
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.12),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(999.0),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.35),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 18.0,
        },
        ..container::Style::default()
    }
}

// -- buttons -----------------------------------------------------------------

fn button_style(background: Color, text: Color, border: Border) -> button::Style {
    button::Style {
        background: Some(Background::Color(background)),
        text_color: text,
        border,
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The one filled button in a view: `--accent` background, ink reversed.
///
/// Hover and press use `--accent-hover`, which is *not* a lightened accent in
/// the light mode (black has nowhere to go) but its own token: `#222222` on
/// white, `#e4e4e7` on black. Disabled greys the fill and keeps the ink, so a
/// disabled button still reads as a button rather than as a hole in the layout.
pub fn filled(t: Tokens, status: button::Status) -> button::Style {
    let (bg, ink) = match status {
        button::Status::Active => (color(t.accent), color(t.on_accent)),
        button::Status::Hovered | button::Status::Pressed => {
            (color(t.accent_hover), color(t.on_accent))
        }
        button::Status::Disabled => (color(t.surface_2), color(t.text_muted)),
    };
    button_style(bg, ink, Border::default().rounded(size::RADIUS_SM))
}

/// A bordered button: `--surface` fill, hairline border, hover to `--surface-2`.
pub fn outlined(t: Tokens, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => color(t.surface_2),
        button::Status::Pressed => color(t.surface_3),
        _ => color(t.surface),
    };
    let border = Border {
        color: match status {
            button::Status::Hovered | button::Status::Pressed => color(t.border_dark),
            _ => color(t.border),
        },
        width: size::BORDER_STRONG,
        radius: Radius::from(size::RADIUS_SM),
    };
    let ink = match status {
        button::Status::Disabled => color(t.text_muted),
        _ => color(t.text),
    };
    button_style(bg, ink, border)
}

/// A borderless control, for the top bar and the small copy buttons.
pub fn quiet(t: Tokens, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => color(t.surface_2),
        button::Status::Pressed => color(t.surface_3),
        _ => color(t.surface_subtle),
    };
    let border = Border {
        color: match status {
            button::Status::Hovered | button::Status::Pressed => color(t.border_dark),
            _ => color(t.border),
        },
        width: size::BORDER_HAIRLINE,
        radius: Radius::from(size::RADIUS_SM),
    };
    button_style(bg, color(t.text), border)
}

/// A 40 px circular control over the meeting dock, on the translucent bar.
pub fn dock_button(t: Tokens, status: button::Status, on: bool) -> button::Style {
    // A disabled dock control is the strict "muted by host" state: the mic is the
    // host's until they release it, so it must not read as a red button that would
    // work if pressed. Same rule as the other buttons here — grey the fill, keep
    // the ink — so the control still reads as a control.
    let ink_on = Color::from_rgb8(0x12, 0x12, 0x14);
    let (bg, ink) = match (status, on) {
        (button::Status::Disabled, _) => (color(t.surface_2), color(t.text_muted)),
        (button::Status::Hovered | button::Status::Pressed, true) => {
            (Color::from_rgba(1.0, 1.0, 1.0, 0.92), ink_on)
        }
        (_, true) => (Color::from_rgb8(0xf2, 0xf2, 0xf3), ink_on),
        (_, false) => (color(t.danger), Color::WHITE),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: ink,
        border: Border::default().rounded(999.0),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// A segmented control: the Stage's fit buttons, its fullscreen toggle, and the
/// stats toggle. The mode in force is filled; the other options are a quiet
/// neutral. Unlike [`dock_button`], an unselected segment is **not** the
/// microphone's muted red — red is reserved for a control that is *doing*
/// something (a muted mic, Leave), never for the option that is merely not in
/// force.
pub fn segment(t: Tokens, status: button::Status, active: bool) -> button::Style {
    let ink_on = Color::from_rgb8(0x12, 0x12, 0x14);
    let (bg, ink) = match (status, active) {
        (button::Status::Disabled, _) => (color(t.surface_2), color(t.text_muted)),
        (button::Status::Hovered | button::Status::Pressed, true) => {
            (Color::from_rgba(1.0, 1.0, 1.0, 0.92), ink_on)
        }
        (_, true) => (Color::from_rgb8(0xf2, 0xf2, 0xf3), ink_on),
        (button::Status::Hovered | button::Status::Pressed, false) => {
            (color(t.surface_2), color(t.text))
        }
        (_, false) => (color(t.surface_2), color(t.text_muted)),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: ink,
        border: Border::default().rounded(999.0),
        shadow: Shadow::default(),
        snap: true,
    }
}

// -- the dock microphone meter ----------------------------------------------

/// The meter's track: the quiet channel the level moves inside, a small pill so
/// the bar reads as one control under the microphone button.
pub fn meter_track(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface_3))),
        border: Border::default().rounded(size::RADIUS_SM),
        ..container::Style::default()
    }
}

/// The meter's filled portion. The palette is monochrome, so the level is drawn
/// in the text ink — visible in both modes and the same "signal" ink the dock's
/// own labels use, rather than a green the design table does not have.
pub fn meter_fill(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.text))),
        border: Border::default().rounded(size::RADIUS_SM),
        ..container::Style::default()
    }
}

// -- inputs ------------------------------------------------------------------

/// A text field: `--surface-subtle` fill, hairline, focus darkens the border.
pub fn field(t: Tokens, status: text_input::Status) -> text_input::Style {
    let (border_color, width) = match status {
        text_input::Status::Focused { .. } => (color(t.border_dark), size::BORDER_STRONG),
        text_input::Status::Hovered => (color(t.border_strong), size::BORDER_HAIRLINE),
        text_input::Status::Disabled => (color(t.border), size::BORDER_HAIRLINE),
        text_input::Status::Active => (color(t.border), size::BORDER_HAIRLINE),
    };
    text_input::Style {
        background: Background::Color(color(t.surface_subtle)),
        border: Border {
            color: border_color,
            width,
            radius: Radius::from(size::RADIUS_SM),
        },
        icon: color(t.text_muted),
        placeholder: color(t.text_muted),
        value: color(t.text),
        selection: color(t.border_strong),
    }
}

/// A checkbox used as a device toggle on the pre-join screen.
pub fn toggle(t: Tokens, status: checkbox::Status) -> checkbox::Style {
    let checked = match status {
        checkbox::Status::Active { is_checked }
        | checkbox::Status::Hovered { is_checked }
        | checkbox::Status::Disabled { is_checked } => is_checked,
    };
    checkbox::Style {
        background: Background::Color(if checked {
            color(t.accent)
        } else {
            color(t.surface)
        }),
        icon_color: color(t.on_accent),
        border: Border {
            color: match status {
                checkbox::Status::Hovered { .. } => color(t.border_dark),
                _ => color(t.border_strong),
            },
            width: size::BORDER_STRONG,
            radius: Radius::from(size::RADIUS_SM),
        },
        text_color: Some(color(t.text)),
    }
}

// -- the QR code -------------------------------------------------------------

/// The QR widget's two colours. Ink on the surface, so it scans in both modes;
/// a quiet zone is drawn by the widget itself.
pub fn qr(t: Tokens) -> qr_code::Style {
    qr_code::Style {
        cell: color(t.text),
        background: color(t.surface),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    #[test]
    fn the_page_paints_the_token_background() {
        assert_eq!(
            page(LIGHT).background,
            Some(Background::Color(color(LIGHT.bg)))
        );
    }

    #[test]
    fn a_hovered_bordered_button_moves_off_the_surface() {
        let active = outlined(LIGHT, button::Status::Active);
        let hovered = outlined(LIGHT, button::Status::Hovered);
        assert_ne!(active.background, hovered.background);
        assert_eq!(
            hovered.background,
            Some(Background::Color(color(LIGHT.surface_2)))
        );
    }

    #[test]
    fn the_filled_button_hover_uses_its_own_token_in_both_modes() {
        for t in [LIGHT, DARK] {
            let active = filled(t, button::Status::Active);
            let hovered = filled(t, button::Status::Hovered);
            assert_eq!(active.background, Some(Background::Color(color(t.accent))));
            assert_eq!(
                hovered.background,
                Some(Background::Color(color(t.accent_hover)))
            );
            // Ink does not move between rest and hover, so contrast cannot
            // regress on the change.
            assert_eq!(active.text_color, hovered.text_color);
        }
    }

    #[test]
    fn the_qr_is_ink_on_the_surface_in_both_modes() {
        assert_eq!(qr(LIGHT).cell, color(LIGHT.text));
        assert_eq!(qr(DARK).cell, color(DARK.text));
        assert_eq!(qr(LIGHT).background, color(LIGHT.surface));
    }

    #[test]
    fn the_meter_fill_is_ink_on_a_quieter_track() {
        for t in [LIGHT, DARK] {
            assert_eq!(
                meter_fill(t).background,
                Some(Background::Color(color(t.text)))
            );
            assert_eq!(
                meter_track(t).background,
                Some(Background::Color(color(t.surface_3)))
            );
            // The track and the fill are distinct surfaces, or the level is
            // invisible whatever its width.
            assert_ne!(meter_fill(t).background, meter_track(t).background);
        }
    }

    #[test]
    fn a_focused_field_strengthens_its_border() {
        let active = field(LIGHT, text_input::Status::Active);
        let focused = field(LIGHT, text_input::Status::Focused { is_hovered: false });
        assert!(focused.border.width > active.border.width);
    }

    #[test]
    fn the_dock_ink_is_light_on_the_dark_bar() {
        // Defect B: the dock status sentence was painted `tokens.text`, which is
        // black in the light mode, on the dock's dark bar. The bar is dark in
        // both modes, so its sentence must use the dock's own light ink. The
        // style must spend `DOCK_INK` and it must stay light; reverting either
        // makes this fail.
        assert_eq!(dock(LIGHT).text_color, Some(color(DOCK_INK)));
        assert_eq!(dock(DARK).text_color, Some(color(DOCK_INK)));
        assert!(
            DOCK_INK.iter().all(|&channel| channel >= 0xC0),
            "the dock ink is too dark to read on the dark bar: {DOCK_INK:?}"
        );
    }

    #[test]
    fn the_dock_leave_control_keeps_white_ink_on_red() {
        let s = dock_button(LIGHT, button::Status::Active, false);
        assert_eq!(s.text_color, Color::WHITE);
    }

    #[test]
    fn a_gallery_card_frame_contrasts_with_the_stage_and_the_picture_surface() {
        // The defect (Step 4): the card surface was within a few values of the
        // black canvas and the frame was painted *under* the opaque shader, so a
        // stopped share looked like one flat black rectangle with floating names.
        // The surfaces measured here are the ones the renderer draws: the canvas
        // is `stage`, the panel is `gallery_card`, and the frame has to separate
        // both from the near-black picture that sits inside it.
        for t in [LIGHT, DARK] {
            let canvas = mean_level_of_rgb(t.stage);
            let Some(Background::Color(panel)) = gallery_card(t).background else {
                panic!("a gallery card has no background");
            };
            let panel_level = mean_level(panel);
            let picture = mean_level_of_rgb(t.tile_bg);

            // The panel is a real step off the canvas, not the same black.
            let panel_lift = panel_level - canvas;
            assert!(
                panel_lift >= 20.0,
                "{t:?}: the card panel is only {panel_lift:.1} above the canvas"
            );
            // The picture is a step below the panel, so the inset reads as a well.
            let picture_drop = panel_level - picture;
            assert!(
                picture_drop >= 10.0,
                "{t:?}: the picture is only {picture_drop:.1} below the card panel"
            );

            // The frame is visible, and contrasts with BOTH the canvas and the
            // panel it is drawn on.
            let frame = gallery_card(t).border;
            assert!(
                frame.width >= size::BORDER_STRONG,
                "{t:?}: frame {} px is thinner than a card frame",
                frame.width
            );
            let ink = mean_level(frame.color);
            assert!(
                (ink - canvas).abs() >= 40.0,
                "{t:?}: the frame ({ink:.0}) does not separate from the canvas ({canvas:.0})"
            );
            assert!(
                (ink - panel_level).abs() >= 40.0,
                "{t:?}: the frame ({ink:.0}) does not separate from the panel ({panel_level:.0})"
            );

            // A peer with no picture is still a distinct card.
            let absent = tile_absent(t);
            assert_ne!(
                absent.background,
                gallery_card(t).background,
                "{t:?}: a camera-less card is the same as a picture card"
            );
            assert!(absent.border.color.a > 0.0);
        }
    }

    /// A color's mean channel, 0..255. The design's tokens are 8-bit; this is the
    /// "how bright is it" number the contrast floors above are stated in.
    fn mean_level(c: Color) -> f32 {
        (c.r + c.g + c.b) / 3.0 * 255.0
    }

    fn mean_level_of_rgb(rgb: [u8; 3]) -> f32 {
        (f32::from(rgb[0]) + f32::from(rgb[1]) + f32::from(rgb[2])) / 3.0
    }
}
