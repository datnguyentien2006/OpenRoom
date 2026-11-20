//! The product's design tokens, as iced sees them.
//!
//! Source of truth: `docs/ui/design.md`, which is itself a port of the four
//! HTML prototypes. This module is a *translation*, not a second design: the
//! same sixteen values, the same two modes, named the same way. A screen refers
//! to a semantic name (`tokens.surface`, `tokens.text_muted`) and never to a hex
//! literal, so the palette can move without a hunt.
//!
//! Why a plain table rather than `Theme::custom`'s six-colour `Palette`: iced's
//! palette has slots for exactly what a widget needs by default, and the design
//! has sixteen tokens (surface layers, borders, the dock). The extra ones live
//! here as data and are read by the style functions in `style.rs`; the palette
//! is derived from the same table so the default widget styling and the custom
//! styling cannot disagree.

use iced::theme::Palette;
use iced::{Color, Theme};

/// One mode's colours. `[u8; 3]` rather than `Color` so the table stays a table:
/// a hex triple is checkable against `design.md` at a glance, and the conversion
/// happens once, in [`color`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tokens {
    pub mode: Mode,
    pub bg: [u8; 3],
    pub surface: [u8; 3],
    pub surface_subtle: [u8; 3],
    pub surface_2: [u8; 3],
    pub surface_3: [u8; 3],
    pub text: [u8; 3],
    pub text_muted: [u8; 3],
    pub border: [u8; 3],
    pub border_strong: [u8; 3],
    pub border_dark: [u8; 3],
    pub accent: [u8; 3],
    /// The filled button's hover fill. Not in `design.md`'s token table but in
    /// its source (`web/src/styles/base.css`): `--accent-hover`. Ink on ink
    /// cannot express hover by going *lighter* only in one mode, so it is its
    /// own value rather than a blend of `accent` and `on_accent`.
    pub accent_hover: [u8; 3],
    pub on_accent: [u8; 3],
    pub stage: [u8; 3],
    pub tile_bg: [u8; 3],
    pub danger: [u8; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

/// The light mode. Values are from `docs/ui/design.md` §Tokens.
pub const LIGHT: Tokens = Tokens {
    mode: Mode::Light,
    bg: [0xff, 0xff, 0xff],
    surface: [0xff, 0xff, 0xff],
    surface_subtle: [0xf8, 0xf9, 0xfa],
    surface_2: [0xf4, 0xf4, 0xf4],
    surface_3: [0xe9, 0xe9, 0xeb],
    text: [0x00, 0x00, 0x00],
    // Darker than the prototype's #888888 on purpose: 7.4:1 instead of 3.5:1.
    text_muted: [0x55, 0x55, 0x55],
    border: [0xe0, 0xe0, 0xe0],
    border_strong: [0xbd, 0xbd, 0xbd],
    border_dark: [0x00, 0x00, 0x00],
    accent: [0x00, 0x00, 0x00],
    accent_hover: [0x22, 0x22, 0x22],
    on_accent: [0xff, 0xff, 0xff],
    stage: [0x00, 0x00, 0x00],
    tile_bg: [0x09, 0x09, 0x0b],
    danger: [0xd1, 0x2d, 0x2d],
};

/// The dark mode. The stage and the tiles are black in both modes: a meeting on
/// white would be a different product.
pub const DARK: Tokens = Tokens {
    mode: Mode::Dark,
    bg: [0x00, 0x00, 0x00],
    surface: [0x09, 0x09, 0x0b],
    surface_subtle: [0x14, 0x14, 0x16],
    surface_2: [0x14, 0x14, 0x16],
    surface_3: [0x1f, 0x1f, 0x22],
    text: [0xff, 0xff, 0xff],
    // 5.9:1 on the dark surfaces.
    text_muted: [0x88, 0x88, 0x8e],
    border: [0x27, 0x27, 0x2a],
    border_strong: [0x3f, 0x3f, 0x46],
    border_dark: [0xff, 0xff, 0xff],
    accent: [0xff, 0xff, 0xff],
    accent_hover: [0xe4, 0xe4, 0xe7],
    on_accent: [0x00, 0x00, 0x00],
    stage: [0x00, 0x00, 0x00],
    tile_bg: [0x11, 0x11, 0x13],
    danger: [0xf2, 0x6b, 0x6b],
};

/// Shape and spacing, in logical pixels. Not per-mode.
///
/// The whole scale is defined once, here, so a screen can use `S5` and mean the
/// same 24 px the web client means. Not every step is read yet — the scale is
/// the design's, not M0's — so dead-code analysis is quieted for the module
/// rather than for each constant.
#[allow(dead_code)]
pub mod size {
    pub const RADIUS_SM: f32 = 6.0;
    pub const RADIUS: f32 = 12.0;
    pub const RADIUS_LG: f32 = 18.0;
    pub const CONTROL: f32 = 44.0;
    pub const BUTTON: f32 = 46.0;
    pub const TOP_BAR: f32 = 64.0;
    /// Cards, inputs and buttons; structural hairlines are 1.0.
    pub const BORDER_STRONG: f32 = 1.5;
    pub const BORDER_HAIRLINE: f32 = 1.0;

    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const S4: f32 = 16.0;
    pub const S5: f32 = 24.0;
    pub const S6: f32 = 32.0;
    pub const S7: f32 = 48.0;
}

pub fn color(rgb: [u8; 3]) -> Color {
    Color::from_rgb8(rgb[0], rgb[1], rgb[2])
}

impl Tokens {
    /// iced's palette, derived from the table above. `primary` is the filled
    /// button's ink, which is the design's one accent; `success` has no hue to
    /// spend in a monochrome palette, so it is the text colour (design.md:
    /// "`--ok` is ink, not green").
    pub fn palette(&self) -> Palette {
        Palette {
            background: color(self.bg),
            text: color(self.text),
            primary: color(self.accent),
            success: color(self.text),
            warning: color(self.text_muted),
            danger: color(self.danger),
        }
    }

    pub fn theme(&self) -> Theme {
        let name = match self.mode {
            Mode::Light => "Zoom Rust Light",
            Mode::Dark => "Zoom Rust Dark",
        };
        // iced routes `Theme::Custom` through `extended_palette`, which needs the
        // background's lightness to decide light/dark; giving it `bg` from the
        // table keeps a custom theme behaving like the built-in ones.
        Theme::custom(name.to_string(), self.palette())
    }
}

/// The mode the app starts in. The design's default is light, and the operator's
/// prototypes are light; the top bar's switch flips `App::dark`, and this is the
/// value it starts from.
pub const PREFERRED_MODE: Mode = Mode::Light;

/// The table for a mode. The app holds a bool (`App::dark`) rather than a
/// `Mode`, so a screen never reaches for a global: the tokens it draws with are
/// an argument, which is what makes a snapshot test able to pin both modes.
pub fn tokens(dark: bool) -> Tokens {
    if dark { DARK } else { LIGHT }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_modes_differ_where_the_design_says_they_do() {
        assert_ne!(LIGHT.bg, DARK.bg);
        assert_ne!(LIGHT.text, DARK.text);
        // The stage is black in both: a meeting on white is a different product.
        assert_eq!(LIGHT.stage, DARK.stage);
        assert_eq!(LIGHT.tile_bg, [0x09, 0x09, 0x0b]);
    }

    #[test]
    fn muted_text_keeps_its_contrast_floor() {
        // design.md's deviation from the prototype: #555 is 7.4:1 on white,
        // #888 is 3.5:1. This is the check that the deviation survived.
        assert_eq!(LIGHT.text_muted, [0x55, 0x55, 0x55]);
        let l = relative_luminance(LIGHT.text_muted);
        let bg = relative_luminance(LIGHT.bg);
        let ratio = (bg + 0.05) / (l + 0.05);
        assert!(
            ratio >= 4.5,
            "contrast {ratio:.1}:1 is under the 4.5:1 floor"
        );
    }

    #[test]
    fn the_dark_muted_text_also_clears_the_floor() {
        let l = relative_luminance(DARK.text_muted);
        let bg = relative_luminance(DARK.surface);
        let ratio = (l + 0.05) / (bg + 0.05);
        assert!(
            ratio >= 4.5,
            "contrast {ratio:.1}:1 is under the 4.5:1 floor"
        );
    }

    #[test]
    fn the_palette_is_derived_from_the_table() {
        let p = LIGHT.palette();
        assert_eq!(p.background, color(LIGHT.bg));
        assert_eq!(p.primary, color(LIGHT.accent));
        // Ink on ink: the light mode's filled button is black with white text.
        assert_eq!(p.primary, Color::BLACK);
    }

    fn relative_luminance(rgb: [u8; 3]) -> f64 {
        fn channel(v: u8) -> f64 {
            let s = f64::from(v) / 255.0;
            if s <= 0.039_28 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(rgb[0]) + 0.7152 * channel(rgb[1]) + 0.0722 * channel(rgb[2])
    }
}
