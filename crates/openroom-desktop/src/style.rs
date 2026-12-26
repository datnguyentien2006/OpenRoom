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
use iced::gradient::{Gradient, Linear};
use iced::widget::{button, checkbox, container, qr_code, text_input};
use iced::{Background, Border, Color, Shadow, Vector};

use crate::theme::{Mode, Tokens, color, color4, size};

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
        color: color(t.border_strong),
        width: size::BORDER_STRONG,
        radius: Radius::from(radius),
    }
}

/// The shadow a floating bar, the drawer or a modal casts. The prototype's
/// `--shadow-float`: soft in the light mode, deep in the dark one.
fn float_shadow(t: Tokens) -> Shadow {
    match t.mode {
        Mode::Light => Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.10),
            offset: Vector::new(0.0, 18.0),
            blur_radius: 50.0,
        },
        Mode::Dark => Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.75),
            offset: Vector::new(0.0, 24.0),
            blur_radius: 60.0,
        },
    }
}

// -- materials ---------------------------------------------------------------
//
// The Liquid Metal x Deep Red override layer from the prototypes
// (`.ui-out/ui-web-desktop/*-redesign.html`, "LIQUID METAL x DEEP RED").
// There are exactly three material surfaces: chrome (light metal), lacquer
// (deep red) and glass (the translucent floating bar). Everything else stays a
// flat token surface plus the metal edge, as in the prototype.

fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}

/// A linear gradient at `degrees`. iced's angle convention is the CSS `deg`
/// one (measured clockwise from "up", y pointing down), so a prototype angle
/// is used verbatim. iced caps a `Linear` gradient at eight stops; every recipe
/// here stays well under that.
fn angled(degrees: f32, stops: &[(f32, Color)]) -> Background {
    let mut linear = Linear::new(degrees.to_radians());
    for &(offset, stop) in stops {
        linear = linear.add_stop(offset, stop);
    }
    Background::Gradient(Gradient::Linear(linear))
}

/// A top-to-bottom linear gradient (the prototype's `180deg`). iced measures
/// the angle counter-clockwise from the positive x axis with y pointing down,
/// so a half turn is straight down.
fn vertical(stops: &[(f32, Color)]) -> Background {
    angled(180.0, stops)
}

/// The light-metal control face (`--chrome`), with the prototype's hard
/// horizon at 46% / 53%.
pub fn chrome(t: Tokens) -> Background {
    match t.mode {
        Mode::Light => vertical(&[
            (0.0, rgb(0xff, 0xff, 0xff)),
            (0.45, rgb(0xf3, 0xf3, 0xf6)),
            (0.52, rgb(0xd3, 0xd3, 0xdb)),
            (1.0, rgb(0xf5, 0xf5, 0xf8)),
        ]),
        Mode::Dark => vertical(&[
            (0.0, rgb(0x42, 0x42, 0x4b)),
            (0.46, rgb(0x1c, 0x1c, 0x22)),
            (0.53, rgb(0x04, 0x04, 0x05)),
            (1.0, rgb(0x24, 0x24, 0x2c)),
        ]),
    }
}

/// The chrome's hover face (`--chrome-hi`): the same metal, one step brighter.
pub fn chrome_hi(t: Tokens) -> Background {
    match t.mode {
        Mode::Light => vertical(&[
            (0.0, rgb(0xff, 0xff, 0xff)),
            (0.45, rgb(0xfa, 0xfa, 0xfc)),
            (0.52, rgb(0xe3, 0xe3, 0xe9)),
            (1.0, rgb(0xff, 0xff, 0xff)),
        ]),
        Mode::Dark => vertical(&[
            (0.0, rgb(0x50, 0x50, 0x5a)),
            (0.46, rgb(0x25, 0x25, 0x2c)),
            (0.53, rgb(0x08, 0x08, 0x0a)),
            (1.0, rgb(0x2c, 0x2c, 0x35)),
        ]),
    }
}

/// The translucent floating-bar material (`--glass`): the dock, the pen dock,
/// toolbars, the reaction popover and the room meta pill.
pub fn glass(t: Tokens) -> Background {
    match t.mode {
        Mode::Light => vertical(&[
            (0.0, Color::from_rgba8(255, 255, 255, 0.94)),
            (0.5, Color::from_rgba8(240, 240, 245, 0.88)),
            (1.0, Color::from_rgba8(224, 224, 231, 0.92)),
        ]),
        Mode::Dark => vertical(&[
            (0.0, Color::from_rgba8(50, 50, 58, 0.92)),
            (0.5, Color::from_rgba8(16, 16, 20, 0.92)),
            (1.0, Color::from_rgba8(28, 28, 34, 0.94)),
        ]),
    }
}

/// A representative opaque colour behind the glass, for contrast checks: the
/// middle stop of [`glass`] composited on the page.
#[cfg(test)]
pub fn glass_base(t: Tokens) -> Color {
    match t.mode {
        Mode::Light => rgb(240, 240, 245),
        Mode::Dark => rgb(16, 16, 20),
    }
}

/// The deep-red lacquer (`--lacquer`): primary actions, active controls, Leave.
pub fn lacquer(t: Tokens) -> Background {
    vertical(&[
        (0.0, color(t.red_hi)),
        (0.46, color(t.red)),
        (0.53, color(t.red_lo)),
        (1.0, color(t.red)),
    ])
}

/// The lacquer under the pointer: the prototype brightens it; iced has no
/// `filter`, so the highlight stop is raised instead.
pub fn lacquer_hi(t: Tokens) -> Background {
    vertical(&[
        (0.0, color(t.red_hi)),
        (0.35, color(t.red_hi)),
        (0.53, color(t.red)),
        (1.0, color(t.red)),
    ])
}

/// The contrast-safe primary CTA face (web `--cta`): a vivid signal red
/// deep enough that white ink clears 4.5:1 in both modes. The brighter
/// `red_bright` stays for the off device glyphs and live signals, which do
/// not carry small text.
pub fn cta(t: Tokens) -> Background {
    vertical(&[
        (0.0, color(t.cta_hover)),
        (0.5, color(t.cta)),
        (1.0, color(t.cta_active)),
    ])
}

/// The CTA under the pointer: the hover face over the base fill.
pub fn cta_hi(t: Tokens) -> Background {
    vertical(&[(0.0, color(t.cta_hover)), (1.0, color(t.cta))])
}

/// The flat indigo selected/active face (light `#4655D5`, dark `#6372F1`).
pub fn indigo(t: Tokens) -> Background {
    Background::Color(color(t.indigo))
}

/// An indigo-selected control face: indigo fill, the mode's contrast-safe ink
/// ([`Tokens::on_indigo`]), hover on `indigo_hi`. Disabled keeps the greyed
/// surface the other buttons use so a dead control never reads as active.
fn indigo_select(t: Tokens, status: button::Status, radius: f32) -> button::Style {
    match status {
        button::Status::Disabled => button_style(
            Background::Color(color(t.surface_2)),
            color(t.text_muted),
            Border::default().rounded(radius),
            Shadow::default(),
        ),
        button::Status::Hovered | button::Status::Pressed => button_style(
            Background::Color(color(t.indigo_hi)),
            color(t.on_indigo),
            Border {
                color: color(t.indigo_hi),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(radius),
            },
            Shadow::default(),
        ),
        button::Status::Active => button_style(
            Background::Color(color(t.indigo)),
            color(t.on_indigo),
            Border {
                color: color(t.indigo),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(radius),
            },
            Shadow::default(),
        ),
    }
}

/// The indigo selected face for a shape control (breakout chips, pen tools):
/// the same fill and ink as a selected segment, at the input/control radius.
pub fn selected(t: Tokens, status: button::Status) -> button::Style {
    indigo_select(t, status, size::RADIUS_XS)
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

/// A card: `--surface` inside the metal edge, at the redesign's large radius.
pub fn card(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface))),
        text_color: Some(color(t.text)),
        border: strong_border(t, size::RADIUS_XL),
        shadow: float_shadow(t),
        ..container::Style::default()
    }
}

/// An inset row: the credential boxes and the pre-join preview mat.
pub fn inset(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface_subtle))),
        text_color: Some(color(t.text)),
        border: hairline(t, size::RADIUS_MD),
        ..container::Style::default()
    }
}

/// The top bar: the chrome face. Its red underline is a separate rule the
/// screen stacks below the bar (iced borders are one colour on all four
/// edges, so a bottom-only line cannot be a border here).
pub fn bar(t: Tokens) -> container::Style {
    container::Style {
        background: Some(chrome(t)),
        text_color: Some(color(t.text)),
        ..container::Style::default()
    }
}

/// The eyebrow pill above the hero title.
pub fn badge(t: Tokens) -> container::Style {
    container::Style {
        background: Some(glass(t)),
        text_color: Some(color(t.text_muted)),
        border: Border {
            color: color4(t.rim),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(999.0),
        },
        ..container::Style::default()
    }
}

/// The floating tooltip: the inverted pill the prototype draws (`--inv-bg` on
/// `--inv-ink`), so a one-word label stays legible over the Stage, a tile or the
/// chrome. A tooltip's style is handed the iced theme rather than our tokens, so
/// this reads the palette derived from the same table.
pub fn tooltip(theme: &iced::Theme) -> container::Style {
    let palette = theme.palette();
    container::Style {
        background: Some(Background::Color(palette.text)),
        text_color: Some(palette.background),
        border: Border::default().rounded(size::RADIUS_SM),
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.22),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 12.0,
        },
        ..container::Style::default()
    }
}

/// The meeting stage: the brushed-metal backdrop. The prototype's two radial
/// glows and its repeating brushed lines are flattened to one vertical sweep
/// here; a repeating texture would need a canvas, and this is the surface the
/// tiles sit on, not the picture itself.
pub fn stage(t: Tokens) -> container::Style {
    let base = color(t.stage);
    let glow = color4(t.glow);
    container::Style {
        background: Some(vertical(&[
            (0.0, over(base, glow.scale_alpha(0.9))),
            (0.45, base),
            (1.0, over(base, glow.scale_alpha(0.45))),
        ])),
        text_color: Some(color(t.text)),
        ..container::Style::default()
    }
}

/// `top` composited over opaque `base`, so a translucent token still yields an
/// opaque gradient stop.
fn over(base: Color, top: Color) -> Color {
    let a = top.a;
    Color {
        r: top.r * a + base.r * (1.0 - a),
        g: top.g * a + base.g * (1.0 - a),
        b: top.b * a + base.b * (1.0 - a),
        a: 1.0,
    }
}

/// The Stage surface with no fill, for a container that sits on the brushed
/// backdrop ([`crate::stage_backdrop`]): it sets the ink only, so the metal
/// shows through.
pub fn stage_clear(t: Tokens) -> container::Style {
    container::Style {
        text_color: Some(color(t.text)),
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
        border: Border::default().rounded(size::RADIUS_XL),
        ..container::Style::default()
    }
}

/// One framed gallery or Stage-strip card: a slate panel a step off the black
/// canvas, with a light frame and rounded corners. The picture is inset inside
/// this frame (`screens::meeting::CARD_INSET`): the container draws its border
/// before its child, so a full-bleed shader would paint over the frame the card
/// exists to show.
///
/// The face follows the mode (see [`tile_video`]): the light mode's silver sweep
/// in daylight, the near-black slate at night. The frame ([`tile_frame`]) is
/// what separates two adjacent cards in either mode.
pub fn gallery_card(t: Tokens) -> container::Style {
    container::Style {
        background: Some(tile_video(t)),
        text_color: Some(tile_ink(t)),
        border: tile_frame(t),
        ..container::Style::default()
    }
}

/// The video tile's face: the prototype's 145° silver sweep in the light mode
/// (`--tile-video-bg`: `#e5e5ea 0%, #f4f4f6 52%, #dcdce2 100%`), and the dark
/// slate the Stage has always drawn at night. Dark keeps its flat colour rather
/// than a gradient: on black, the slate is already the design's tile.
fn tile_video(t: Tokens) -> Background {
    match t.mode {
        Mode::Light => angled(
            145.0,
            &[
                (0.0, rgb(0xe5, 0xe5, 0xea)),
                (0.52, rgb(0xf4, 0xf4, 0xf6)),
                (1.0, rgb(0xdc, 0xdc, 0xe2)),
            ],
        ),
        Mode::Dark => Background::Color(card_surface(t, [0.075, 0.075, 0.085])),
    }
}

/// The ink a tile's own labels are written in: the prototype's `--tile-ink`
/// (`#09090b` on the light silver, near-white on the dark slate).
pub fn tile_ink(t: Tokens) -> Color {
    match t.mode {
        Mode::Light => rgb(0x09, 0x09, 0x0b),
        Mode::Dark => Color::WHITE,
    }
}

/// The card a participant with no camera picture gets: the same frame, lifted
/// further so it reads as a person rather than a dead frame. In the light mode
/// it is the prototype's flat `--tile-bg` (`#ebebf0`) with a white avatar
/// circle; at night the slate is lifted as before.
pub fn tile_absent(t: Tokens) -> container::Style {
    container::Style {
        background: Some(match t.mode {
            Mode::Light => Background::Color(rgb(0xeb, 0xeb, 0xf0)),
            Mode::Dark => Background::Color(card_surface(t, [0.13, 0.13, 0.15])),
        }),
        text_color: Some(tile_ink(t)),
        border: tile_frame(t),
        ..container::Style::default()
    }
}

/// The avatar circle on a camera-less card: white in the light mode, the
/// prototype's `--tile-avatar-bg` slate at night, with the initials in
/// [`tile_ink`].
pub fn tile_avatar(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(match t.mode {
            Mode::Light => Color::WHITE,
            Mode::Dark => rgb(0x1c, 0x1c, 0x22),
        })),
        text_color: Some(tile_ink(t)),
        border: Border {
            color: match t.mode {
                Mode::Light => Color::from_rgba8(9, 9, 11, 0.08),
                Mode::Dark => Color::from_rgba8(255, 255, 255, 0.10),
            },
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(999.0),
        },
        ..container::Style::default()
    }
}

/// The active-speaker emphasis: the same card as [`gallery_card`], with its
/// frame swapped for a bright, slightly heavier ring. The ring is the Deep Red
/// highlight in both modes: the light mode's black accent would vanish on the
/// dark slate at night, and red is the design's "live" signal. The thicker
/// border draws over the card's normal edge without changing the card's box, so
/// a room does not reflow when someone speaks.
pub fn speaking_card(t: Tokens) -> container::Style {
    container::Style {
        background: Some(tile_video(t)),
        text_color: Some(tile_ink(t)),
        border: Border {
            color: color(t.indigo),
            width: 2.5,
            radius: Radius::from(size::RADIUS_XL),
        },
        ..container::Style::default()
    }
}

/// The in-meeting side drawer: the participants list and the chat transcript on
/// a subtle surface with a hairline edge, so it reads as an attached panel rather
/// than the black stage it sits beside. Sized by the caller.
pub fn drawer(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface))),
        text_color: Some(color(t.text)),
        border: strong_border(t, size::RADIUS_XL),
        shadow: float_shadow(t),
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

/// The edge shared by a framed card and a camera-less card. It has to separate
/// the card from whatever the stage is beneath and from the near-black picture
/// inside it: a translucent white on the night stage, a graphite hairline on the
/// light silver tile. Either way it keeps two adjacent pictures from merging
/// into one slab.
fn tile_frame(t: Tokens) -> Border {
    let color = match t.mode {
        Mode::Light => Color::from_rgba(0.35, 0.35, 0.40, 0.85),
        Mode::Dark => Color::from_rgba(1.0, 1.0, 1.0, 0.42),
    };
    Border {
        color,
        width: size::BORDER_STRONG,
        radius: Radius::from(size::RADIUS_XL),
    }
}

/// The participant name over a video tile: a frosted pill in the tile's own ink.
/// It sits on the picture, not on a surface token, so it follows the tile face:
/// the prototype's `rgba(255,255,255,.84)` with dark ink on the light silver,
/// and the translucent dark pill with white ink on the night slate. The pill's
/// fill is what keeps the ink legible on a bright frame.
pub fn name_pill(t: Tokens) -> container::Style {
    match t.mode {
        Mode::Light => container::Style {
            background: Some(Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.84))),
            text_color: Some(rgb(0x09, 0x09, 0x0b)),
            border: Border {
                color: Color::from_rgba8(9, 9, 11, 0.08),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(999.0),
            },
            ..container::Style::default()
        },
        Mode::Dark => container::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.55))),
            text_color: Some(Color::WHITE),
            border: Border::default().rounded(999.0),
            ..container::Style::default()
        },
    }
}

/// The floating pen dock: glass at the prototype's 26 px radius, the metal
/// rim, and the float shadow that lifts it off the Stage.
pub fn pen_dock(t: Tokens) -> container::Style {
    container::Style {
        background: Some(glass(t)),
        text_color: Some(color(t.text)),
        border: Border {
            color: color4(t.rim),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(size::RADIUS_PEN),
        },
        shadow: float_shadow(t),
        ..container::Style::default()
    }
}

/// The floating meeting dock: the glass bar, edged with the rim highlight.
pub fn dock(t: Tokens) -> container::Style {
    container::Style {
        text_color: Some(color(t.text)),
        background: Some(glass(t)),
        border: Border {
            color: color4(t.rim),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(999.0),
        },
        shadow: float_shadow(t),
        ..container::Style::default()
    }
}

/// A glass pill nested inside the dock or floating over the Stage (the centre
/// control cluster, the whiteboard pager, the breakout HUD): the dock's own
/// glass and rim without a second drop shadow.
pub fn glass_pill(t: Tokens) -> container::Style {
    container::Style {
        text_color: Some(color(t.text)),
        background: Some(glass(t)),
        border: Border {
            color: color4(t.rim),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(999.0),
        },
        ..container::Style::default()
    }
}

/// The room-meta pill in the top bar: the glass chip the room code and the
/// measured latency sit in, as in the prototype's `.room-meta`.
pub fn room_meta(t: Tokens) -> container::Style {
    container::Style {
        text_color: Some(color(t.text)),
        background: Some(glass(t)),
        border: Border {
            color: color4(t.rim),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(999.0),
        },
        ..container::Style::default()
    }
}

/// The live dot in the room-meta pill. The prototype breathes it with
/// `slowPulse`; iced has no animation, so it is the static red "live" dot.
pub fn pulse_dot(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.red_hi))),
        border: Border::default().rounded(999.0),
        ..container::Style::default()
    }
}

/// The 2 px indigo accent under the active segmented tab (the prototype's
/// `.seg-tab.on` inset shadow, drawn as its own rule because iced borders are
/// one colour on all four edges).
pub fn tab_accent(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.indigo))),
        ..container::Style::default()
    }
}

/// A raised metal card: the breakout manager, the transition card and the
/// other modal faces that float over the Stage.
pub fn metal_card(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface))),
        text_color: Some(color(t.text)),
        border: Border {
            color: color(t.border_strong),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(size::RADIUS_XL),
        },
        shadow: float_shadow(t),
        ..container::Style::default()
    }
}

/// The quick device popover's face: glass at the prototype's 16 px radius,
/// with the float shadow that lifts it off the Stage.
pub fn quick_popover(t: Tokens) -> container::Style {
    container::Style {
        text_color: Some(color(t.text)),
        background: Some(glass(t)),
        border: Border {
            color: color4(t.rim),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(size::RADIUS_MD),
        },
        shadow: float_shadow(t),
        ..container::Style::default()
    }
}

// -- buttons -----------------------------------------------------------------

fn button_style(
    background: Background,
    text: Color,
    border: Border,
    shadow: Shadow,
) -> button::Style {
    button::Style {
        background: Some(background),
        text_color: text,
        border,
        shadow,
        snap: true,
    }
}

/// The glow a lacquered control throws, the prototype's red-tinted drop shadow.
fn lacquer_shadow(t: Tokens) -> Shadow {
    Shadow {
        color: Color {
            a: 0.42,
            ..color(t.red)
        },
        offset: Vector::new(0.0, 4.0),
        blur_radius: 14.0,
    }
}

/// The CTA's edge and glow: a clean rim in the active CTA tone and a matching
/// red ambient shadow.
fn cta_style(t: Tokens, hovered: bool) -> (Background, Color, Border, Shadow) {
    let bg = if hovered { cta_hi(t) } else { cta(t) };
    let border = Border {
        color: color(t.cta_active),
        width: size::BORDER_HAIRLINE,
        radius: Radius::from(size::RADIUS_XS),
    };
    let shadow = Shadow {
        color: Color {
            a: 0.45,
            ..color(t.cta)
        },
        offset: Vector::new(0.0, 4.0),
        blur_radius: 14.0,
    };
    (bg, color(t.cta_ink), border, shadow)
}

/// The one filled button in a view: the contrast-safe CTA face, white ink.
///
/// Hover and press move to the CTA hover stops ([`cta_hi`]); iced has no CSS
/// `filter`, so the stops move instead. Disabled greys the fill and keeps the
/// ink, so a disabled button still reads as a button rather than as a hole in
/// the layout.
pub fn filled(t: Tokens, status: button::Status) -> button::Style {
    match status {
        button::Status::Disabled => button_style(
            Background::Color(color(t.surface_2)),
            color(t.text_muted),
            Border::default().rounded(size::RADIUS_XS),
            Shadow::default(),
        ),
        button::Status::Hovered | button::Status::Pressed => {
            let (bg, ink, border, shadow) = cta_style(t, true);
            button_style(bg, ink, border, shadow)
        }
        button::Status::Active => {
            let (bg, ink, border, shadow) = cta_style(t, false);
            button_style(bg, ink, border, shadow)
        }
    }
}

/// A bordered button: the chrome face, hover to its brighter variant.
pub fn outlined(t: Tokens, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => chrome_hi(t),
        _ => chrome(t),
    };
    let border = Border {
        color: match status {
            button::Status::Hovered | button::Status::Pressed => color(t.border_dark),
            _ => color(t.border_strong),
        },
        width: size::BORDER_HAIRLINE,
        radius: Radius::from(size::RADIUS_XS),
    };
    let ink = match status {
        button::Status::Disabled => color(t.text_muted),
        _ => color(t.text),
    };
    button_style(bg, ink, border, Shadow::default())
}

/// A borderless control, for the top bar and the small copy buttons: the glass
/// pill, brightening on hover.
pub fn quiet(t: Tokens, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => chrome_hi(t),
        _ => glass(t),
    };
    let border = Border {
        color: match status {
            button::Status::Hovered | button::Status::Pressed => color(t.border_dark),
            _ => color(t.border_strong),
        },
        width: size::BORDER_HAIRLINE,
        radius: Radius::from(999.0),
    };
    button_style(bg, color(t.text), border, Shadow::default())
}

/// A 40 px circular control over the meeting dock, on the glass bar.
///
/// `on` is the neutral face; `on == false` is the pressed/active toggle (hand
/// raised, a picker open, the pen armed, the whiteboard up) and spends the
/// semantic indigo with its contrast-safe ink — never red. Only Leave's
/// lacquer and the bright-red primary/danger faces are red.
pub fn dock_button(t: Tokens, status: button::Status, on: bool) -> button::Style {
    // A disabled dock control is the strict "muted by host" state: the mic is the
    // host's until they release it, so it must not read as a red button that would
    // work if pressed. Same rule as the other buttons here — grey the fill, keep
    // the ink — so the control still reads as a control.
    let (bg, ink, border): (Background, Color, Border) = match (status, on) {
        (button::Status::Disabled, _) => (
            Background::Color(color(t.surface_2)),
            color(t.text_muted),
            Border::default().rounded(999.0),
        ),
        (button::Status::Hovered | button::Status::Pressed, false) => (
            Background::Color(color(t.indigo_hi)),
            color(t.on_indigo),
            Border {
                color: color(t.indigo_hi),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(999.0),
            },
        ),
        (_, false) => (
            Background::Color(color(t.indigo)),
            color(t.on_indigo),
            Border {
                color: color(t.indigo),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(999.0),
            },
        ),
        (button::Status::Hovered | button::Status::Pressed, true) => (
            chrome_hi(t),
            color(t.text),
            Border::default().rounded(999.0),
        ),
        (_, true) => (
            chrome(t),
            color(t.text),
            Border {
                color: color(t.border_strong),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(999.0),
            },
        ),
    };
    button_style(bg, ink, border, Shadow::default())
}

/// A dock control that is a live signal (this seat is sharing its screen):
/// the bright signal red face with white ink, matching the web dock's
/// `.ctl.sharing`, never the indigo selected face used by ordinary toggles.
pub fn dock_live(t: Tokens, status: button::Status) -> button::Style {
    let (bg, ink, border) = match status {
        button::Status::Disabled => (
            Background::Color(color(t.surface_2)),
            color(t.text_muted),
            Border::default().rounded(999.0),
        ),
        button::Status::Hovered => (
            Background::Color(color(t.red_bright_hover)),
            Color::WHITE,
            Border {
                color: color(t.red_bright_hover),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(999.0),
            },
        ),
        button::Status::Pressed => (
            Background::Color(color(t.red_bright_active)),
            Color::WHITE,
            Border {
                color: color(t.red_bright_active),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(999.0),
            },
        ),
        button::Status::Active => (
            Background::Color(color(t.red_bright)),
            Color::WHITE,
            Border {
                color: color(t.red_bright),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(999.0),
            },
        ),
    };
    let shadow = if matches!(status, button::Status::Disabled) {
        Shadow::default()
    } else {
        Shadow {
            color: Color {
                a: 0.45,
                ..color(t.red_bright)
            },
            offset: Vector::new(0.0, 0.0),
            blur_radius: 14.0,
        }
    };
    button_style(bg, ink, border, shadow)
}

/// The Leave control: the one red button that keeps the deep reflective
/// lacquer. Everything else red is [`bright`].
pub fn dock_leave(t: Tokens, status: button::Status) -> button::Style {
    let (bg, ink) = match status {
        button::Status::Disabled => (Background::Color(color(t.surface_2)), color(t.text_muted)),
        button::Status::Hovered | button::Status::Pressed => (lacquer_hi(t), Color::WHITE),
        _ => (lacquer(t), Color::WHITE),
    };
    button_style(bg, ink, Border::default().rounded(999.0), lacquer_shadow(t))
}

/// A segmented control: the Stage's fit buttons, its fullscreen toggle, and the
/// stats toggle. The mode in force is the semantic indigo chip with its
/// contrast-safe ink; the other options are a quiet neutral. An unselected
/// segment is **never** red-filled — red is reserved for the primary CTA, danger
/// and Leave (which keeps the lacquer), never for an inactive option.
pub fn segment(t: Tokens, status: button::Status, active: bool) -> button::Style {
    if active {
        indigo_select(t, status, 999.0)
    } else {
        let (bg, ink) = match status {
            button::Status::Hovered | button::Status::Pressed => {
                (color(t.surface_3), color(t.text))
            }
            _ => (color(t.surface_2), color(t.text_muted)),
        };
        button_style(
            Background::Color(bg),
            ink,
            Border::default().rounded(999.0),
            Shadow::default(),
        )
    }
}

// -- the split mic / camera pill ---------------------------------------------
//
// The prototype's `.split-ctl`: one pill holding the device toggle and a caret
// that opens the device picker, split by a hairline. Its "off" face is chrome
// with a *dashed* red edge; iced's `Border` has no dash pattern, so the pill's
// own border stays invisible and a canvas layer draws the dashed stroke
// (`screens::meeting::DashedPill`).

/// The pill around a split control: the chrome face. When the device is off the
/// container carries no visible border at all - the dashed red edge is the
/// canvas layer drawn beneath the buttons - so a solid hairline cannot show
/// through the dashes' gaps.
pub fn split_pill(t: Tokens, off: bool) -> container::Style {
    container::Style {
        background: Some(chrome(t)),
        text_color: Some(color(t.text)),
        border: if off {
            Border::default().rounded(999.0)
        } else {
            Border {
                color: color(t.border_strong),
                width: size::BORDER_HAIRLINE,
                radius: Radius::from(999.0),
            }
        },
        ..container::Style::default()
    }
}

/// The split pill's main toggle: transparent inside the pill, with the icon ink
/// as its state. Off spends the Deep Red highlight on the glyph (the prototype's
/// `.split-ctl.off .main-btn`), so a muted mic or a stopped camera is the red
/// signal without filling the whole control.
pub fn split_main(t: Tokens, status: button::Status, off: bool) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => {
            Some(Background::Color(color(t.surface_3)))
        }
        _ => None,
    };
    let ink = match status {
        button::Status::Disabled => color(t.text_muted),
        // The off glyph is the bright signal red (critical: mic muted, camera
        // stopped), never the dark lacquer that belongs to Leave alone.
        _ if off => color(t.red_bright),
        _ => color(t.text),
    };
    button::Style {
        background,
        text_color: ink,
        border: Border::default().rounded(999.0),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The caret beside it: the same transparent face, in the muted ink that says
/// "this opens something" rather than "this toggles the device".
pub fn split_caret(t: Tokens, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => {
            Some(Background::Color(color(t.surface_3)))
        }
        _ => None,
    };
    button::Style {
        background,
        text_color: color(t.text_muted),
        border: Border::default().rounded(999.0),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The hairline between a split pill's two buttons.
pub fn split_hairline(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.border_strong))),
        ..container::Style::default()
    }
}

/// The count badge pinned to an icon-only control (the prototype's
/// `.badge-num`): the semantic indigo pill with the mode's contrast-safe ink.
pub fn count_badge(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.indigo))),
        text_color: Some(color(t.on_indigo)),
        border: Border::default().rounded(999.0),
        ..container::Style::default()
    }
}

// -- the dock microphone meter ----------------------------------------------

/// The meter's track: the quiet channel the level moves inside, a small pill so
/// the bar reads as one control under the microphone button.
pub fn meter_track(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface_3))),
        border: Border::default().rounded(999.0),
        ..container::Style::default()
    }
}

/// The meter's filled portion, in the semantic indigo selection colour: the
/// level reads as the same active hue the selected controls use, not as a
/// danger/recording red.
pub fn meter_fill(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.indigo))),
        border: Border::default().rounded(999.0),
        ..container::Style::default()
    }
}

// -- inputs ------------------------------------------------------------------

/// A text field: `--surface-subtle` fill, hairline, focus takes the indigo
/// border and selection tint.
pub fn field(t: Tokens, status: text_input::Status) -> text_input::Style {
    let (border_color, width) = match status {
        text_input::Status::Focused { .. } => (color(t.indigo), size::BORDER_STRONG),
        text_input::Status::Hovered => (color(t.border_strong), size::BORDER_HAIRLINE),
        text_input::Status::Disabled => (color(t.border), size::BORDER_HAIRLINE),
        text_input::Status::Active => (color(t.border), size::BORDER_HAIRLINE),
    };
    text_input::Style {
        background: Background::Color(color(t.surface)),
        border: Border {
            color: border_color,
            width,
            radius: Radius::from(size::RADIUS_MD),
        },
        icon: color(t.text_muted),
        placeholder: color(t.text_muted),
        value: color(t.text),
        selection: color(t.selection),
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
        background: if checked {
            // A checked switch is "on"/selected: semantic indigo, never red.
            indigo(t)
        } else {
            Background::Color(color(t.surface))
        },
        icon_color: if checked {
            color(t.on_indigo)
        } else {
            color(t.text_muted)
        },
        border: Border {
            color: match status {
                checkbox::Status::Hovered { .. } => color(t.border_dark),
                _ => color(t.border_strong),
            },
            width: size::BORDER_STRONG,
            radius: Radius::from(size::RADIUS_XS),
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

// -- the annotation bar, the floating notice and the fullscreen field ---------

/// The annotation toolbar's fill: the prototype's `#4655D5`.
pub fn ann_bar_fill() -> Color {
    Color::from_rgb8(0x46, 0x55, 0xD5)
}

/// The in-window annotation/presenter toolbar's face: one flat indigo pill with
/// white ink and *no* border or shadow. The bar floats over the shared picture,
/// so an edge or a drop shadow would read as a second frame on top of it -
/// the colour alone is what makes it legible.
pub fn ann_bar(_t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(ann_bar_fill())),
        text_color: Some(Color::WHITE),
        border: Border::default(),
        shadow: Shadow::default(),
        ..container::Style::default()
    }
}

/// A control inside the annotation bar: no chrome of its own - the indigo is
/// the only surface - white ink, brightening with a translucent white wash on
/// hover and staying washed while it is the chosen tool.
pub fn ann_segment(status: button::Status, active: bool) -> button::Style {
    let wash = match (status, active) {
        (button::Status::Hovered | button::Status::Pressed, _) => {
            Color::from_rgba(1.0, 1.0, 1.0, 0.24)
        }
        (_, true) => Color::from_rgba(1.0, 1.0, 1.0, 0.16),
        _ => Color::TRANSPARENT,
    };
    button_style(
        Background::Color(wash),
        Color::WHITE,
        Border::default(),
        Shadow::default(),
    )
}

/// The floating notice: an opaque panel a step off the page, with the float
/// shadow that lifts it over whatever it covers. It is drawn as a Stack layer,
/// not a row, so an error never pushes the screen under it.
pub fn toast(t: Tokens) -> container::Style {
    container::Style {
        background: Some(Background::Color(color(t.surface))),
        text_color: Some(color(t.text)),
        border: Border {
            color: color(t.border_strong),
            width: size::BORDER_HAIRLINE,
            radius: Radius::from(size::RADIUS_MD),
        },
        shadow: float_shadow(t),
        ..container::Style::default()
    }
}

/// Pure `#000000`: the fullscreen Stage's whole-window field, so the shader's
/// letterbox bars and the page behind them are one black surface rather than
/// black bars on brushed metal.
pub fn blackout() -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::BLACK)),
        ..container::Style::default()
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
        assert_eq!(hovered.background, Some(chrome_hi(LIGHT)));
        assert_eq!(active.background, Some(chrome(LIGHT)));
    }

    #[test]
    fn the_filled_button_hover_moves_to_the_cta_hover_face_in_both_modes() {
        for t in [LIGHT, DARK] {
            let active = filled(t, button::Status::Active);
            let hovered = filled(t, button::Status::Hovered);
            assert_eq!(active.background, Some(cta(t)));
            assert_eq!(hovered.background, Some(cta_hi(t)));
            assert_ne!(active.background, hovered.background);
            // White CTA ink on the CTA face in both rest and hover, so contrast
            // cannot regress on the change.
            assert_eq!(active.text_color, color(t.cta_ink));
            assert_eq!(active.text_color, hovered.text_color);
        }
    }

    #[test]
    fn the_filled_cta_and_its_hover_states_clear_aa() {
        for t in [LIGHT, DARK] {
            for status in [
                button::Status::Active,
                button::Status::Hovered,
                button::Status::Pressed,
            ] {
                let style = filled(t, status);
                let ink = style.text_color;
                assert_eq!(ink, color(t.cta_ink));
                let Some(Background::Gradient(Gradient::Linear(linear))) = style.background else {
                    panic!("the CTA face is not a gradient: {t:?}");
                };
                for stop in linear.stops.iter().flatten() {
                    let ratio = contrast(stop.color, ink);
                    assert!(
                        ratio >= 4.5,
                        "{t:?} {status:?}: CTA stop {:?} with ink is only {ratio:.2}:1",
                        stop.color
                    );
                }
            }
            for face in [t.cta, t.cta_hover, t.cta_active] {
                let ratio = contrast(color(face), color(t.cta_ink));
                assert!(
                    ratio >= 4.5,
                    "{t:?}: CTA face {face:?} is only {ratio:.2}:1 with its ink"
                );
            }
        }
    }

    #[test]
    fn the_materials_keep_their_horizon_and_follow_the_mode() {
        // The liquid-metal look is the hard 46%/53% horizon: a gradient whose
        // stops are ordered and whose light/dark faces differ.
        let chrome_light = chrome(LIGHT);
        let chrome_dark = chrome(DARK);
        assert_ne!(chrome_light, chrome_dark);
        for background in [chrome_light, glass(LIGHT), lacquer(LIGHT)] {
            let Background::Gradient(Gradient::Linear(linear)) = background else {
                panic!("a material is not a linear gradient");
            };
            let offsets: Vec<f32> = linear
                .stops
                .iter()
                .flatten()
                .map(|stop| stop.offset)
                .collect();
            assert!(offsets.len() >= 3, "a material needs at least three stops");
            assert!(
                offsets.windows(2).all(|pair| pair[0] < pair[1]),
                "material stops are not ordered: {offsets:?}"
            );
        }
    }

    #[test]
    fn the_qr_is_ink_on_the_surface_in_both_modes() {
        assert_eq!(qr(LIGHT).cell, color(LIGHT.text));
        assert_eq!(qr(DARK).cell, color(DARK.text));
        assert_eq!(qr(LIGHT).background, color(LIGHT.surface));
    }

    #[test]
    fn the_glass_pills_share_the_glass_and_the_rim() {
        // The dock's nested pills (centre cluster, room-meta, pager, HUD) are
        // one material: the same glass as the dock, at the pill radius, with
        // the red live dot spending the signal colour rather than the ink.
        for t in [LIGHT, DARK] {
            assert_eq!(glass_pill(t).background, Some(glass(t)));
            assert_eq!(room_meta(t).background, Some(glass(t)));
            assert_eq!(glass_pill(t).border.radius, Radius::from(999.0));
            assert_eq!(
                pulse_dot(t).background,
                Some(Background::Color(color(t.red_hi)))
            );
            assert_eq!(
                tab_accent(t).background,
                Some(Background::Color(color(t.indigo)))
            );
        }
    }

    #[test]
    fn the_meter_fill_is_indigo_on_a_quieter_track() {
        for t in [LIGHT, DARK] {
            assert_eq!(
                meter_fill(t).background,
                Some(Background::Color(color(t.indigo)))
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
    fn the_dock_ink_clears_its_glass_in_both_modes() {
        // Defect B's lesson kept: the dock's sentence must contrast with the bar
        // it is actually painted on. The bar is now glass, which follows the
        // mode, so the ink follows too - and the floor is checked, not assumed.
        for t in [LIGHT, DARK] {
            let ink = dock(t).text_color.expect("the dock has ink");
            let ratio = contrast(ink, glass_base(t));
            assert!(
                ratio >= 4.5,
                "{t:?}: dock ink is only {ratio:.1}:1 on the glass"
            );
        }
    }

    /// WCAG relative contrast between two opaque colours.
    fn contrast(a: Color, b: Color) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn luminance(c: Color) -> f32 {
        fn channel(v: f32) -> f32 {
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
    }

    #[test]
    fn the_dock_leave_control_keeps_white_ink_on_red() {
        let s = dock_leave(LIGHT, button::Status::Active);
        assert_eq!(s.text_color, Color::WHITE);
    }

    #[test]
    fn only_leave_keeps_the_lacquer() {
        // The operator's rule: Leave is the one reflective dark-red control;
        // primary CTAs and danger use the bright signal red, active toggles
        // use the semantic indigo, and never the reverse.
        let leave = dock_leave(LIGHT, button::Status::Active);
        let toggle = dock_button(LIGHT, button::Status::Active, false);
        assert_eq!(leave.background, Some(lacquer(LIGHT)));
        assert_ne!(leave.background, Some(cta(LIGHT)));
        // An active dock toggle is indigo, not red at all.
        assert_eq!(
            toggle.background,
            Some(Background::Color(color(LIGHT.indigo)))
        );
        assert_eq!(toggle.text_color, color(LIGHT.on_indigo));
        assert_ne!(toggle.background, Some(cta(LIGHT)));
        assert_ne!(leave.background, toggle.background);
        // The primary CTA face is the contrast-safe CTA red with white ink.
        for t in [LIGHT, DARK] {
            let cta_face = filled(t, button::Status::Active);
            assert_eq!(cta_face.background, Some(cta(t)));
            assert_eq!(cta_face.text_color, color(t.cta_ink));
            // The signal red keeps its loud, text-free role (off glyphs/live).
            assert!(
                t.red_bright[0] > 0xd0,
                "the signal red is too dark: {:?}",
                t.red_bright
            );
            // Off device glyphs are the bright signal red, not the lacquer.
            let off = split_main(t, button::Status::Active, true);
            assert_eq!(off.text_color, color(t.red_bright));
            assert_ne!(off.text_color, color(t.red));
        }
    }

    #[test]
    fn the_live_share_dock_spends_the_signal_red_not_indigo() {
        for t in [LIGHT, DARK] {
            let live = dock_live(t, button::Status::Active);
            assert_eq!(
                live.background,
                Some(Background::Color(color(t.red_bright)))
            );
            assert_eq!(live.text_color, Color::WHITE);
            assert_ne!(
                live.background,
                Some(Background::Color(color(t.indigo))),
                "{t:?}: a live share must not wear the selected-indigo face"
            );
            assert_eq!(
                dock_live(t, button::Status::Hovered).background,
                Some(Background::Color(color(t.red_bright_hover)))
            );
            assert_eq!(
                dock_live(t, button::Status::Pressed).background,
                Some(Background::Color(color(t.red_bright_active)))
            );
            // The plain (not-sharing) Share face stays neutral chrome.
            let idle = dock_button(t, button::Status::Active, true);
            assert_ne!(idle.background, live.background);
        }
    }

    #[test]
    fn active_and_selected_controls_use_indigo_not_the_signal_red() {
        for t in [LIGHT, DARK] {
            let seg = segment(t, button::Status::Active, true);
            assert_eq!(seg.background, Some(Background::Color(color(t.indigo))));
            assert_eq!(seg.text_color, color(t.on_indigo));
            assert_ne!(seg.background, Some(cta(t)));
            let hovered_seg = segment(t, button::Status::Hovered, true);
            assert_eq!(
                hovered_seg.background,
                Some(Background::Color(color(t.indigo_hi)))
            );
            let chip = selected(t, button::Status::Active);
            assert_eq!(chip.background, Some(Background::Color(color(t.indigo))));
            assert_eq!(chip.text_color, color(t.on_indigo));
            assert_eq!(speaking_card(t).border.color, color(t.indigo));
            assert_eq!(
                tab_accent(t).background,
                Some(Background::Color(color(t.indigo)))
            );
            let badge = count_badge(t);
            assert_eq!(badge.background, Some(Background::Color(color(t.indigo))));
            assert_eq!(badge.text_color, Some(color(t.on_indigo)));
            // Checked toggle uses the same indigo fill and its contrast-safe tick.
            let checked = toggle(t, checkbox::Status::Active { is_checked: true });
            assert_eq!(checked.background, indigo(t));
            assert_eq!(checked.icon_color, color(t.on_indigo));
            // A focused field's border is indigo; its selection is the soft
            // indigo tint that keeps the value ink at or above 4.5:1.
            let focused = field(t, text_input::Status::Focused { is_hovered: false });
            assert_eq!(focused.border.color, color(t.indigo));
            assert_eq!(focused.selection, color(t.selection));
        }
    }

    #[test]
    fn a_gallery_card_frame_contrasts_with_the_stage_and_the_picture_surface() {
        // The defect (Step 4): the card surface was within a few values of the
        // black canvas and the frame was painted *under* the opaque shader, so a
        // stopped share looked like one flat black rectangle with floating names.
        // The surfaces measured here are the ones the renderer draws: the canvas
        // is `stage`, the panel is `gallery_card`, and the frame has to separate
        // both from the near-black picture that sits inside it.
        //
        // The light mode's face is now the prototype's silver sweep, which by
        // design sits at the light stage's own level - the frame is what
        // separates the card there. So the panel-lift floor is the night mode's
        // rule, and the light mode is held to its exact gradient instead
        // (`the_light_tile_is_the_prototypes_silver_sweep`).
        for t in [LIGHT, DARK] {
            let canvas = mean_level_of_rgb(t.stage);
            let panel_level = mean_level(mean_of(
                gallery_card(t)
                    .background
                    .expect("a gallery card has a background"),
            ));
            let picture = mean_level_of_rgb(t.tile_bg);

            if t.mode == Mode::Dark {
                // The panel is a real step off the canvas, not the same surface.
                let panel_lift = (panel_level - canvas).abs();
                assert!(
                    panel_lift >= 20.0,
                    "{t:?}: the card panel is only {panel_lift:.1} off the canvas"
                );
            }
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

    #[test]
    fn the_light_tile_is_the_prototypes_silver_sweep() {
        // The light mode's tile face is the prototype's 145deg silver sweep,
        // stop for stop; the dark mode keeps the flat slate it always drew.
        let Some(Background::Gradient(Gradient::Linear(linear))) = gallery_card(LIGHT).background
        else {
            panic!("the light gallery card is not a gradient");
        };
        assert!(
            (linear.angle.0 - 145_f32.to_radians()).abs() < 1e-6,
            "the tile sweep is at {} rad, not 145deg",
            linear.angle.0
        );
        let stops: Vec<(f32, Color)> = linear
            .stops
            .iter()
            .flatten()
            .map(|stop| (stop.offset, stop.color))
            .collect();
        assert_eq!(
            stops,
            vec![
                (0.0, rgb(0xe5, 0xe5, 0xea)),
                (0.52, rgb(0xf4, 0xf4, 0xf6)),
                (1.0, rgb(0xdc, 0xdc, 0xe2)),
            ]
        );
        assert!(matches!(
            gallery_card(DARK).background,
            Some(Background::Color(_))
        ));
        // The absent card is the prototype's flat light tile, and its ink is the
        // dark `--tile-ink`; the night mode keeps the white ink on the slate.
        assert_eq!(
            tile_absent(LIGHT).background,
            Some(Background::Color(rgb(0xeb, 0xeb, 0xf0)))
        );
        assert_eq!(tile_ink(LIGHT), rgb(0x09, 0x09, 0x0b));
        assert_eq!(tile_ink(DARK), Color::WHITE);
        // The name pill follows the tile: frosted white with dark ink by day,
        // the translucent dark pill with white ink at night.
        assert_eq!(
            name_pill(LIGHT).background,
            Some(Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.84)))
        );
        assert_eq!(name_pill(LIGHT).text_color, Some(rgb(0x09, 0x09, 0x0b)));
        assert_eq!(name_pill(DARK).text_color, Some(Color::WHITE));
    }

    #[test]
    fn the_split_pill_spends_red_only_on_the_off_glyph() {
        // The prototype's rule: the pill is chrome in both states, the dashed
        // red edge (a canvas) marks "off", and the glyph itself is the red ink
        // while the caret stays muted.
        for t in [LIGHT, DARK] {
            let off = split_pill(t, true);
            let on = split_pill(t, false);
            assert_eq!(off.background, Some(chrome(t)));
            assert_eq!(on.background, Some(chrome(t)));
            // Off hides the container border: the dashed canvas is the edge.
            assert_eq!(off.border.width, 0.0);
            assert!(on.border.width > 0.0);

            let main_off = split_main(t, button::Status::Active, true);
            let main_on = split_main(t, button::Status::Active, false);
            assert_eq!(main_off.text_color, color(t.red_bright));
            assert_eq!(main_on.text_color, color(t.text));
            assert_eq!(
                split_caret(t, button::Status::Active).text_color,
                color(t.text_muted)
            );
        }
    }

    #[test]
    fn the_tooltip_inverts_the_page() {
        // A tooltip has no background by default in iced; ours is the
        // prototype's inverted pill, so its ink and fill always contrast.
        for t in [LIGHT, DARK] {
            let theme = t.theme();
            let face = tooltip(&theme);
            assert_eq!(
                face.background,
                Some(Background::Color(theme.palette().text))
            );
            assert_eq!(face.text_color, Some(theme.palette().background));
        }
    }

    #[test]
    fn the_annotation_bar_is_the_flat_indigo_with_white_ink() {
        // The operator's spec: #4655D5, white text and icons, no visible border
        // or shadow. A bar floating over the picture with an edge of its own
        // reads as a second frame.
        for t in [LIGHT, DARK] {
            let face = ann_bar(t);
            assert_eq!(
                face.background,
                Some(Background::Color(Color::from_rgb8(0x46, 0x55, 0xD5))),
                "{t:?}: the annotation bar is not the prototype's indigo"
            );
            assert_eq!(face.text_color, Some(Color::WHITE));
            assert_eq!(face.border, Border::default(), "{t:?}: a border is drawn");
            assert_eq!(face.shadow, Shadow::default(), "{t:?}: a shadow is drawn");

            let idle = ann_segment(button::Status::Active, false);
            assert_eq!(idle.text_color, Color::WHITE);
            assert_eq!(idle.border, Border::default());
            assert_eq!(idle.shadow, Shadow::default());
            // A chosen tool is a wash of white, never a second opaque surface.
            let chosen = ann_segment(button::Status::Active, true);
            assert_eq!(chosen.text_color, Color::WHITE);
            assert_ne!(chosen.background, idle.background);
        }
    }

    #[test]
    fn the_fullscreen_field_is_pure_black() {
        // Zero-crop fullscreen letterboxes: the bars are the shader's black, and
        // the page behind them must be the same #000000 - not the brushed metal
        // backdrop, which would show as a frame around the picture.
        assert_eq!(blackout().background, Some(Background::Color(Color::BLACK)));
        assert_eq!(Color::BLACK, Color::from_rgb8(0, 0, 0));
    }

    #[test]
    fn the_floating_notice_is_a_lifted_panel() {
        // An error that floats must read as a card over the page: an opaque
        // face, a visible edge and the float shadow - and no Fill of its own,
        // since the layer around it does the placing.
        for t in [LIGHT, DARK] {
            let face = toast(t);
            assert_eq!(face.background, Some(Background::Color(color(t.surface))));
            assert!(face.border.width > 0.0, "{t:?}: the notice lost its edge");
            assert!(
                face.shadow.blur_radius > 0.0,
                "{t:?}: the notice is not lifted off the page"
            );
        }
    }

    /// The mean colour of a background: a flat colour as itself, a gradient as
    /// the mean of its stops (a fair "how bright is the face" number).
    fn mean_of(background: Background) -> Color {
        match background {
            Background::Color(color) => color,
            Background::Gradient(Gradient::Linear(linear)) => {
                let stops: Vec<Color> = linear.stops.iter().flatten().map(|s| s.color).collect();
                let n = stops.len().max(1) as f32;
                Color {
                    r: stops.iter().map(|c| c.r).sum::<f32>() / n,
                    g: stops.iter().map(|c| c.g).sum::<f32>() / n,
                    b: stops.iter().map(|c| c.b).sum::<f32>() / n,
                    a: 1.0,
                }
            }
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
