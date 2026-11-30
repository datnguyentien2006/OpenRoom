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

/// One video tile. The edge is a translucent hairline rather than transparent:
/// a near-black tile on the black Stage needs a visible frame, or two solid-black
/// camera pictures read as one slab.
pub fn tile(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.tile_bg))),
        text_color: Some(color(t.on_accent)),
        border: tile_frame(),
        ..container::Style::default()
    }
}

/// The card a participant with no camera picture gets: a slate tile, one step
/// off the video tile's near-black so it reads as a person rather than a dead
/// frame, with the same visible edge.
pub fn tile_absent(t: Tokens) -> container::Style {
    let bg = color(t.tile_bg);
    container::Style {
        background: Some(Background::Color(Color {
            r: (bg.r + 0.10).min(1.0),
            g: (bg.g + 0.10).min(1.0),
            b: (bg.b + 0.12).min(1.0),
            a: 1.0,
        })),
        text_color: Some(Color::WHITE),
        border: tile_frame(),
        ..container::Style::default()
    }
}

/// The edge shared by a video tile and a camera-less card. Both tiles are
/// near-black and always sit on the black Stage, so the frame is a fixed
/// translucent white rather than a surface token: it has to stay legible over
/// near-black in both modes, which is what keeps two adjacent black pictures from
/// merging into one slab.
fn tile_frame() -> Border {
    Border {
        color: Color::from_rgba(1.0, 1.0, 1.0, 0.35),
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

/// The floating meeting dock.
pub fn dock(_t: Tokens) -> container::Style {
    container::Style {
        text_color: Some(Color::from_rgb8(0xf2, 0xf2, 0xf3)),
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
    fn a_focused_field_strengthens_its_border() {
        let active = field(LIGHT, text_input::Status::Active);
        let focused = field(LIGHT, text_input::Status::Focused { is_hovered: false });
        assert!(focused.border.width > active.border.width);
    }

    #[test]
    fn the_dock_leave_control_keeps_white_ink_on_red() {
        let s = dock_button(LIGHT, button::Status::Active, false);
        assert_eq!(s.text_color, Color::WHITE);
    }

    #[test]
    fn a_video_tile_has_a_visible_edge_and_a_camera_less_card_is_distinct() {
        // The defect: the tile border was `Color::TRANSPARENT`, so two solid-black
        // camera frames on the black Stage merged into one nameless slab.
        for t in [LIGHT, DARK] {
            let frame = tile(t);
            assert!(
                frame.border.width > 0.0 && frame.border.color.a > 0.0,
                "a video tile has no visible border"
            );
            let absent = tile_absent(t);
            assert_ne!(
                absent.background, frame.background,
                "a camera-less card is the same black as a video frame"
            );
            assert!(absent.border.color.a > 0.0);
        }
    }
}
