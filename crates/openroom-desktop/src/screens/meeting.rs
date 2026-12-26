//! Meeting: the tile grid, fed synthetic frames or a live session.
//!
//! This is the meeting the milestone is measuring: a 5×5 grid of 640×360
//! pictures at 30 fps. With no credential the tiles are synthetic — the frame
//! budget is isolated from the codec, which is what the budget run needs. When
//! the client holds a seat the media thread subscribes to the room and the tiles
//! are the decoded H.264 pictures of the people actually in it. Since ADR-0024
//! the tile is a shader rather than an image: the decoder's I420 planes are
//! uploaded as three textures and the colour matrix runs on the GPU. The header
//! reports the decode report and the governor's decision when a session is live,
//! and the generation cost when it is not, so a stalled or expensive grid is
//! visible on the screen the budget is measured on rather than only in the probe
//! JSON. When the room shares a screen the same screen grows a **Stage**: the
//! presenter's picture in the room's chosen fit (fill, fit, or 1:1 with a pan),
//! with the camera tiles in a strip beneath it — the cameras keep their place, so
//! a share never hides the people.

use iced::widget::{
    MouseArea, Stack, button, canvas, checkbox, column, container, row, scrollable, shader, text,
    text_input, tooltip,
};
use iced::{Alignment, Element, Length, Task, mouse};

use openroom_client_core::breakout::transition::{
    TimerTone, countdown_tone, format_mmss, toast_alive,
};
use openroom_client_core::files::{FileOffer, OfferStatus, human_size};
use openroom_client_core::join::Role;
use openroom_client_core::reactions::ReactionOverlayState;
use openroom_client_media::camera_supervisor::CameraState;
use openroom_client_media::device_select::{
    DeviceInfo, DeviceKind, DeviceSelection, FallbackReason,
};
use openroom_client_media::screen_source::{CaptureTarget, TargetLabel};
use openroom_client_media::window_tabs::BrowserTabInfo;
use openroom_proto::api::SharePolicy;
use openroom_proto::breakout::AssignmentMode;
use openroom_proto::datachannel::{ReactionKind, sender_id_for_participant};
use std::collections::HashMap;
use std::path::PathBuf;

use crate::app::{App, CopyKind, Message, pen_color_as_wb, pen_size_as_wb, pen_tool_as_wb};
use crate::breakout_ui::BreakoutMsg;
use crate::i18n::{self, K, Lang};
use crate::net;
use crate::net_quality::{NetQuality, metrics_suffix};
use crate::pen::{DOCK_W, GripProgram, PenColor, PenMsg, PenProgram, PenSize, PenState, PenTool};
use crate::screens::Meeting;
use crate::screens::PanelTab;
use crate::screens::STAGE_FIT;
use crate::screens::frame;
use crate::screens::presenter_label;
use crate::style;
use crate::theme::{Tokens, color, size};
use crate::tile::{self, Fit, GalleryTile, Tile};
use crate::ui::icons::{Icon, svg_icon};
use crate::whiteboard::{AnnMsg, AnnotationProgram, WbMsg, WbTool};

/// Columns in the grid. 25 tiles is 5×5, so the shape is square and every tile
/// is the same size — a ragged last row would make one tile's cost different
/// from its neighbours' and blur the measurement.
const COLUMNS: usize = 5;

/// The camera strip's height under a shared screen, in logical pixels. Fixed so
/// the Stage takes every pixel the strip does not, whatever the room's size.
pub(crate) const THUMB_H: f32 = 112.0;

/// One thumbnail's width: 16:9 at [`THUMB_H`], the shape a camera is captured
/// in. The strip scrolls horizontally when the room holds more people than fit,
/// rather than shrinking every tile to nothing or stretching one to the full
/// window — a single camera used to be a 1200 px band.
const THUMB_W: f32 = 199.0;

/// How many cameras the strip shows. A room larger than this keeps the Stage and
/// its first cameras rather than shrinking every thumbnail to nothing; the
/// participant count is in the header.
pub(crate) const MAX_THUMBS: usize = 12;

/// One press of a pan control, in source pixels.
const PAN_STEP: f32 = 120.0;

/// The Stage bar's height. Fixed, and applied to the bar itself: the bar is the
/// floating pill over the picture (windowed and fullscreen), and its fixed
/// height keeps it one predictable row whatever the controls it carries.
const BAR_H: f32 = 28.0;

/// The scale factor the view assumes when it decides whether a 1:1 picture is
/// bigger than the Stage. iced hands the real factor to the shader and not to
/// the layout, so the view treats a logical pixel as a device pixel: that errs
/// towards drawing the controls, and `tile::one_to_one_pan_limit` then clamps
/// any press on a picture that actually fits to no movement at all.
const PAN_SCALE: f32 = 1.0;

/// The longest presenter name the Stage bar draws before it cuts to an ellipsis.
/// The bar shares one row with four to eight controls, and a name that wraps
/// pushes them off it.
const NAME_MAX: usize = 40;

/// The gap between adjacent gallery cards and between grid rows. Wide enough
/// that two cards never read as one panel: the gutter is canvas, and the frame of
/// each card is drawn on top of it.
const GRID_GUTTER: f32 = size::S3;

/// The canvas margin around the whole grid.
const GRID_PAD: f32 = size::S4;

/// How far a card's picture is inset inside its frame. A container paints its
/// border *before* its child, so a shader that filled the whole cell would cover
/// the frame; the inset keeps the picture inside the card, and 6 px also keeps the
/// shader's square corner inside the frame's 14 px rounded corner.
const CARD_INSET: f32 = 6.0;

/// The widest a gallery card grows. Capped at the M1 tile width so a room of one
/// or two people does not blow each picture up to the whole stage. It is a size
/// ceiling only: [`gallery_columns`] is what puts two peers in two side-by-side
/// columns, and this keeps those two cards a normal size rather than filling the
/// window.
const MAX_CELL_W: f32 = 640.0;

// -- control chrome ---------------------------------------------------------
//
// The redesign draws controls as glyphs, with the words in a floating tooltip
// (the prototype's `.ibtn` + `[data-tip]`). These helpers are that pattern:
// one tinted SVG, wrapped in `iced::widget::tooltip` with the same i18n label
// the control used to print. Every call site keeps its `widget::Id` and its
// `on_press` message, so a test that used to find the button by its text finds
// it by id instead.

/// One glyph, tinted and optionally turned. The embedded line icons are
/// symbolic (`currentColor`), so the tint is the ink the button's state
/// resolves; `turn` is radians, clockwise on screen (a chevron points up at
/// 0, right at +90°, down at 180°, left at -90°).
fn control_icon(
    icon: Icon,
    ink: iced::Color,
    size: f32,
    turn: f32,
) -> iced::widget::svg::Svg<'static> {
    svg_icon(icon, size)
        .rotation(turn)
        .style(move |_, _| iced::widget::svg::Style { color: Some(ink) })
}

/// A control with its label as a floating tooltip. The label is the same
/// catalogue sentence the control used to show, so nothing new needs a
/// translation. The tooltip is the inverted pill (`style::tooltip`), since
/// iced's default tooltip has no background at all.
fn tip<'a>(
    content: impl Into<Element<'a, Message>>,
    label: &str,
    position: tooltip::Position,
) -> Element<'a, Message> {
    tooltip(content, text(label.to_string()).size(11), position)
        .gap(6.0)
        .style(style::tooltip)
        .into()
}

/// An icon-only button: the glyph on a `face` style, the label in a tooltip.
/// `press` is `None` for a disabled control, matching the text buttons it
/// replaces (iced reports `Disabled` to the style, so a dead control still
/// reads as dead rather than as a hoverable one that does nothing).
fn glyph_button<'a>(
    icon: Icon,
    ink: iced::Color,
    size: f32,
    label: &str,
    press: Option<Message>,
    position: tooltip::Position,
    // `'static`: the button's own content is static (an embedded SVG), so iced
    // fixes the widget's lifetime there and the style closure must outlive it.
    // Every caller captures only `Copy` data (tokens, a bool), so this costs
    // nothing.
    face: impl Fn(button::Status) -> button::Style + 'static,
) -> Element<'a, Message> {
    let mut control = button(control_icon(icon, ink, size, 0.0))
        .padding([size::S1, size::S2])
        .style(move |_, status| face(status));
    if let Some(message) = press {
        control = control.on_press(message);
    }
    tip(control, label, position)
}

/// The split mic/camera pill's geometry, from the prototype's `.split-ctl`: a
/// 30 px main toggle, a one-pixel hairline, a 16 px caret, and 2 px of padding.
const SPLIT_MAIN: f32 = 30.0;
const SPLIT_CARET: f32 = 16.0;
const SPLIT_PAD: f32 = 2.0;
const SPLIT_W: f32 = SPLIT_PAD * 2.0 + SPLIT_MAIN + 1.0 + SPLIT_CARET;
const SPLIT_H: f32 = SPLIT_MAIN + SPLIT_PAD * 2.0;

/// The dashed red edge of an "off" split pill.
///
/// iced's `Border` has no dash pattern, so the stroke is a canvas program.
/// It is drawn between the pill's chrome face and its buttons: `Stack`
/// hit-tests topmost first, and this program ignores input, so every press
/// still lands on the button it is aimed at.
struct DashedPill {
    ink: iced::Color,
}

impl<Message> canvas::Program<Message> for DashedPill {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        // Half the stroke inside the bounds, so the edge is not clipped.
        let inset = 0.75;
        let width = (bounds.width - inset * 2.0).max(1.0);
        let height = (bounds.height - inset * 2.0).max(1.0);
        let path = canvas::Path::rounded_rectangle(
            iced::Point::new(inset, inset),
            iced::Size::new(width, height),
            iced::border::Radius::from(height / 2.0),
        );
        frame.stroke(
            &path,
            canvas::Stroke {
                width: 1.5,
                line_dash: canvas::LineDash {
                    segments: &[4.0, 3.0],
                    offset: 0,
                },
                ..canvas::Stroke::default().with_color(self.ink)
            },
        );
        vec![frame.into_geometry()]
    }
}

/// The unified device pill: the main toggle, a hairline, and the caret that
/// opens the device picker (`Message::ToggleDevices`, the same message the
/// header's device control sends). Off draws chrome with the dashed red edge
/// and the red-highlight glyph; on keeps the plain metal face.
fn split_control<'a>(
    tokens: Tokens,
    lang: Lang,
    icon: Icon,
    off: bool,
    main_label: K,
    main_press: Option<Message>,
) -> Element<'a, Message> {
    let ink = if off {
        color(tokens.red_bright)
    } else {
        color(tokens.text)
    };
    let mut main = button(control_icon(icon, ink, 18.0, 0.0))
        .width(Length::Fixed(SPLIT_MAIN))
        .height(Length::Fixed(SPLIT_MAIN))
        .padding(0.0)
        .style(move |_, status| style::split_main(tokens, status, off));
    if let Some(message) = main_press {
        main = main.on_press(message);
    }
    let caret = button(control_icon(
        Icon::Chevron,
        color(tokens.text_muted),
        12.0,
        0.0,
    ))
    .width(Length::Fixed(SPLIT_CARET))
    .height(Length::Fixed(SPLIT_MAIN))
    .padding(0.0)
    .on_press(Message::ToggleDevices)
    .style(move |_, status| style::split_caret(tokens, status));
    let hairline = container(
        iced::widget::Space::new()
            .width(Length::Fixed(1.0))
            .height(Length::Fixed(18.0)),
    )
    .style(move |_| style::split_hairline(tokens));
    let face = row![
        tip(main, i18n::t(lang, main_label), tooltip::Position::Top),
        hairline,
        tip(
            caret,
            i18n::t(lang, K::RoomDevicesButton),
            tooltip::Position::Top,
        ),
    ]
    .align_y(Alignment::Center);
    // Layered: the pill's chrome face, then the dashed edge (only when off),
    // then the buttons. The edge is drawn *under* the buttons, and a canvas
    // captures no pointer input, so every press lands on the button it aims at.
    let base = container(iced::widget::Space::new())
        .width(Length::Fixed(SPLIT_W))
        .height(Length::Fixed(SPLIT_H))
        .style(move |_| style::split_pill(tokens, off));
    let buttons = container(face)
        .width(Length::Fixed(SPLIT_W))
        .height(Length::Fixed(SPLIT_H))
        .padding(SPLIT_PAD);
    let mut stack = Stack::new().push(base);
    if off {
        stack = stack.push(
            canvas::Canvas::new(DashedPill {
                ink: iced::Color {
                    a: 0.65,
                    ..color(tokens.red_bright)
                },
            })
            .width(Length::Fixed(SPLIT_W))
            .height(Length::Fixed(SPLIT_H)),
        );
    }
    stack.push(buttons).into()
}

/// One dock toggle, icon-only: the glyph on the dock's own button material,
/// with the label in a tooltip above it (the dock sits at the window's foot).
fn dock_toggle<'a>(
    tokens: Tokens,
    lang: Lang,
    icon: Icon,
    label: K,
    press: Option<Message>,
    on: bool,
) -> Element<'a, Message> {
    // The ink follows the face the style will paint: the mode's contrast-safe
    // ink on the indigo active face, the text ink on chrome, muted when the
    // control is disabled.
    let ink = if press.is_none() {
        color(tokens.text_muted)
    } else if on {
        color(tokens.text)
    } else {
        color(tokens.on_indigo)
    };
    let mut control = button(control_icon(icon, ink, 18.0, 0.0))
        .padding(size::S2)
        .style(move |_, status| style::dock_button(tokens, status, on));
    if let Some(message) = press {
        control = control.on_press(message);
    }
    tip(control, i18n::t(lang, label), tooltip::Position::Top)
}

/// A live dock toggle (this seat is sharing its screen): white glyph on the
/// signal-red face, with the same disabled/muted and tooltip rules as the
/// ordinary [`dock_toggle`].
fn dock_live_toggle<'a>(
    tokens: Tokens,
    lang: Lang,
    icon: Icon,
    label: K,
    press: Option<Message>,
) -> Element<'a, Message> {
    let ink = if press.is_none() {
        color(tokens.text_muted)
    } else {
        iced::Color::WHITE
    };
    let mut control = button(control_icon(icon, ink, 18.0, 0.0))
        .padding(size::S2)
        .style(move |_, status| style::dock_live(tokens, status));
    if let Some(message) = press {
        control = control.on_press(message);
    }
    tip(control, i18n::t(lang, label), tooltip::Position::Top)
}

/// The Leave control: the one red button that keeps the deep reflective
/// lacquer. Every other red control in the app is the bright signal red.
fn dock_leave_toggle<'a>(tokens: Tokens, lang: Lang, press: Message) -> Element<'a, Message> {
    tip(
        button(control_icon(Icon::Leave, iced::Color::WHITE, 18.0, 0.0))
            .padding(size::S2)
            .on_press(press)
            .style(move |_, status| style::dock_leave(tokens, status)),
        i18n::t(lang, K::RoomLeave),
        tooltip::Position::Top,
    )
}

/// An icon with a count badge pinned to its top-right corner (the prototype's
/// `.badge-num` on an icon-only control). Zero draws the bare glyph. The outer
/// container only places the badge; the inner one is the badge itself, so the
/// red pill is numeral-sized rather than covering the glyph.
fn badged_icon(
    tokens: Tokens,
    icon: Icon,
    ink: iced::Color,
    size: f32,
    count: usize,
) -> Element<'static, Message> {
    let glyph = control_icon(icon, ink, size, 0.0);
    if count == 0 {
        return glyph.into();
    }
    Stack::new()
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .push(glyph)
        .push(
            container(
                container(
                    text(count.to_string())
                        .size(9)
                        .color(color(tokens.on_indigo)),
                )
                .padding([0.0, 3.0])
                .style(move |_| style::count_badge(tokens)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Right)
            .align_y(iced::alignment::Vertical::Top),
        )
        .into()
}

/// An icon with a small red dot pinned to its top-right corner (the
/// prototype's `.badge-dot`), for unread chat. `show` false draws the bare
/// glyph.
fn dotted_icon(
    tokens: Tokens,
    icon: Icon,
    ink: iced::Color,
    size: f32,
    show: bool,
) -> Element<'static, Message> {
    let glyph = control_icon(icon, ink, size, 0.0);
    if !show {
        return glyph.into();
    }
    Stack::new()
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .push(glyph)
        .push(
            container(
                container(
                    iced::widget::Space::new()
                        .width(Length::Fixed(6.0))
                        .height(Length::Fixed(6.0)),
                )
                .style(move |_| style::pulse_dot(tokens)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Right)
            .align_y(iced::alignment::Vertical::Top),
        )
        .into()
}

/// What the Stage is showing. Pure, so the view's three arms are testable
/// without a session, a decoder or a GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageScreen {
    /// Nobody shares a screen this client subscribes to: the camera grid is the
    /// whole screen, exactly as M2 drew it.
    Grid,
    /// A share is on and its first keyframe has not been decoded yet. An empty
    /// black cell would read as a decode fault, so the Stage says what it is
    /// waiting for.
    Waiting,
    /// The presenter's screen.
    Presenting,
}

/// This client's own share, as the Stage needs it: whether it is running, and
/// whether the window is excluded from desktop capture, so the captured display
/// cannot contain the Stage mirroring itself. `excluded` is only consulted while
/// `sharing` is true.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalShare {
    pub sharing: bool,
    pub excluded: bool,
}

/// The Stage's state from the two facts the model holds: whether there is a
/// presenter slot at all, and whether a picture has arrived for it.
pub fn stage_screen(presenting: bool, has_picture: bool) -> StageScreen {
    match (presenting, has_picture) {
        (false, _) => StageScreen::Grid,
        (true, false) => StageScreen::Waiting,
        (true, true) => StageScreen::Presenting,
    }
}

/// The card the Stage shows when it has no picture. A local share whose window
/// could not be excluded from capture withholds its preview on purpose - drawing
/// it would mirror the display inside itself - so its card says the preview is
/// off rather than that a keyframe is late. Any other missing picture is a share
/// still waiting for its first decoded frame. Pure so both cases are testable.
pub fn stage_card(local: LocalShare) -> K {
    if local.sharing && !local.excluded {
        K::StageBlocked
    } else {
        K::StageWaiting
    }
}

/// The Stage's own actions, carried by `Message::Stage`. The fit and pan state
/// they change lives on `Meeting::live`, and `SetFullscreen` records the window
/// mode on `App::window_fullscreen`; the view never mutates the model itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StageMsg {
    /// Choose a fit directly. The bar carries one button per mode, so the
    /// control names the shape it selects rather than the one it would cycle to.
    SetFit(Fit),
    /// Nudge the 1:1 view by `(dx, dy)` source pixels.
    Pan(f32, f32),
    /// Put the 1:1 view back on the picture's centre.
    ResetPan,
    /// Ask the window for fullscreen (`true`) or windowed (`false`).
    SetFullscreen(bool),
    /// A pointer move over the fullscreen Stage resets the HUD's idle clock.
    HudPoke,
    /// The pointer entered (`true`) or left (`false`) the fullscreen HUD/strip:
    /// holds the HUD awake while hovered and restarts its idle countdown on exit.
    HudHover(bool),
    /// A drag on the bar's grip started at this pointer position, in window
    /// coordinates, laid out in a Stage of this size. The app remembers the
    /// bar's origin and follows the pointer globally, so leaving the grip band
    /// does not end the drag.
    AnnBarDragStart(iced::Point, iced::Size),
    /// The drag ended (release, focus loss or cancel): forget it.
    AnnBarDragEnd,
}

/// Apply a Stage action. A meeting with no live session — the synthetic budget
/// grid — has nothing to fit, so every action is a no-op there.
pub fn on_stage(app: &mut App, msg: StageMsg) -> Task<Message> {
    // Fullscreen is a window property, so it is the one action that returns a
    // task; the model records the state so the button can name the way back.
    if let StageMsg::SetFullscreen(on) = msg {
        // The synthetic grid has no live session, so there is nothing to put
        // fullscreen and every Stage action is a no-op there.
        if app.meeting.as_ref().and_then(|m| m.live.as_ref()).is_none() {
            return Task::none();
        }
        // Fullscreen is a window property, so it is the one action that returns
        // a task. The flag lives on the app rather than the session, so a path
        // that drops the session can still give the window back
        // (`app::restore_windowed`).
        app.window_fullscreen = on;
        // A window-mode change mounts or unmounts the fullscreen HUD: clear
        // any hover the old layer left behind (its MouseArea exit never
        // arrives), then show the HUD and start its idle countdown on entry.
        app.stage_hud.reset();
        if on {
            app.stage_hud.poke();
        }
        // Entering fullscreen refits the Stage; leaving it does not, so a 1:1
        // the user chose inside fullscreen survives the way back.
        let entering = if on {
            app.meeting
                .as_mut()
                .and_then(|meeting| meeting.live.as_mut())
        } else {
            None
        };
        if let Some(live) = entering {
            // The fullscreen Stage is the whole window, so the picture must fill
            // it at once: a 1:1 fit left over from windowed mode opened
            // fullscreen still at 1:1 — a small picture floating in black. Reset
            // both the fit and the pan.
            live.fit = STAGE_FIT;
            live.pan = [0.0, 0.0];
        }
        let mode = if on {
            iced::window::Mode::Fullscreen
        } else {
            iced::window::Mode::Windowed
        };
        return iced::window::latest()
            .and_then(move |id| iced::window::set_mode::<Message>(id, mode));
    }

    // The annotation bar's drag is a placement, not a media control: it is
    // handled even when no live session is up (the bar's layer is only drawn
    // over a share, but a release that lands as the share ends must not be
    // lost), and it never touches the Stage's fit. It is app state, not canvas
    // state: the press anchors it in window space and the global pointer
    // subscription moves it, so a pointer that leaves the grip band (or the
    // Stage) keeps dragging. The release only drops it; the last position is
    // already stored.
    if let StageMsg::AnnBarDragStart(anchor, avail) = msg {
        app.ann_bar_place.avail = Some(avail);
        let origin = ann_bar_place_in(&app.ann_bar_place, avail);
        app.ann_drag = Some(crate::pen::DragState { anchor, origin });
        return Task::none();
    }
    if let StageMsg::AnnBarDragEnd = msg {
        ann_bar_drag_end(&mut app.ann_drag);
        return Task::none();
    }

    // A pointer move over the fullscreen HUD is a placement, not a media
    // control: it must land even while a breakout drain has no live session
    // (the window is still fullscreen and the HUD is still the only way back).
    if let StageMsg::HudPoke = msg {
        app.stage_hud.poke();
        return Task::none();
    }
    if let StageMsg::HudHover(hovered) = msg {
        app.stage_hud.set_hover(hovered);
        return Task::none();
    }

    let Some(live) = app
        .meeting
        .as_mut()
        .and_then(|meeting| meeting.live.as_mut())
    else {
        return Task::none();
    };
    match msg {
        StageMsg::SetFit(fit) => live.fit = fit,
        StageMsg::Pan(dx, dy) => live.pan_by(dx, dy),
        StageMsg::ResetPan => live.pan = [0.0, 0.0],
        // Handled above.
        StageMsg::SetFullscreen(_)
        | StageMsg::AnnBarDragStart(..)
        | StageMsg::AnnBarDragEnd
        | StageMsg::HudPoke
        | StageMsg::HudHover(_) => {}
    }
    Task::none()
}

/// Turn the gallery page by `delta` pages and push the new visibility to the
/// media thread. The stored page is clamped into the pages the room actually
/// has, so a press past either end is a no-op rather than a blank grid; the
/// priority sync then sends only the cameras whose visibility flipped.
pub fn on_gallery_page(app: &mut App, delta: i32) -> Task<Message> {
    let Some(meeting) = app.meeting.as_mut() else {
        return Task::none();
    };
    if let Some(live) = meeting.live.as_mut() {
        let total = live.layout.publishers.len();
        let pages = crate::screens::gallery_total_pages(total, live.gallery_page_size);
        let current =
            crate::screens::gallery_clamped_page(live.gallery_page, live.gallery_page_size, total);
        let next = (i64::try_from(current).unwrap_or(0) + i64::from(delta))
            .clamp(0, i64::try_from(pages).unwrap_or(1) - 1);
        live.gallery_page = usize::try_from(next).unwrap_or(0);
    }
    meeting.sync_gallery_priorities();
    Task::none()
}

/// Whether the pan controls are drawn. Only the 1:1 fit pans, and only while the
/// picture is bigger than the Stage: with the whole picture on screen the arrows
/// move nothing, and five dead buttons are what they did on every 1:1 share.
pub fn pan_controls(fit: Fit, overflows: bool) -> bool {
    fit.pans() && overflows
}

/// The presenter's name cut to one line. A display name is the participant's own
/// and can be longer than the bar has room for; the cut is on a character
/// boundary so a multi-byte name cannot be split mid-character.
fn one_line(name: &str) -> String {
    // A name that carries a newline (a pasted value) keeps its first line only:
    // the bar is a fixed-height row, so the rest would be clipped anyway.
    let name = name.split(['\r', '\n']).next().unwrap_or("");
    if name.chars().count() <= NAME_MAX {
        return name.to_string();
    }
    let mut cut: String = name.chars().take(NAME_MAX).collect();
    cut.push('…');
    cut
}

/// The fullscreen control's label: the action, so it names the mode it will
/// switch *to* — "Fullscreen" while windowed, "Windowed" while fullscreen.
/// Pure so the label can be asserted without a window.
fn fullscreen_label(fullscreen: bool) -> K {
    if fullscreen {
        K::StageWindowed
    } else {
        K::StageFullscreen
    }
}

/// The room-wide moderation strip: the lock badge every participant sees, then
/// the switches a host or co-host owns — lock/unlock, the share policy, and
/// stopping another participant's share (a co-host only a guest's). `None` when
/// an open room is seen by a guest, so nothing is drawn that the server would
/// refuse. Gated on the server's own statement of this client's role, not on how
/// the seat was created.
fn host_strip<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    meeting: &'a Meeting,
) -> Option<Element<'a, Message>> {
    let moderator = app.my_role().is_some_and(Role::can_moderate);
    if !app.room_locked && !moderator {
        return None;
    }
    let mut bar = row![].spacing(size::S1).align_y(Alignment::Center);
    if app.room_locked {
        bar = bar.push(
            container(
                text(i18n::t(lang, K::RoomLocked))
                    .size(11)
                    .color(color(tokens.text_muted)),
            )
            .id(room_lock_badge_id()),
        );
    }
    if moderator {
        let locked = app.room_locked;
        let lock_ink = if locked {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        let lock_key = if locked {
            K::RoomUnlockRoom
        } else {
            K::RoomLockRoom
        };
        bar = bar.push(
            container(glyph_button(
                Icon::Lock,
                lock_ink,
                14.0,
                i18n::t(lang, lock_key),
                Some(Message::Moderate(net::ModAction::Lock(!locked))),
                tooltip::Position::Bottom,
                move |status| style::segment(tokens, status, locked),
            ))
            .id(host_lock_id()),
        );
        let host_only = meeting
            .live
            .as_ref()
            .is_some_and(|live| live.share.policy == "host_only");
        let policy_ink = if host_only {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        let (policy_key, next) = if host_only {
            (K::RoomSharePolicyAll, SharePolicy::All)
        } else {
            (K::RoomSharePolicyHostOnly, SharePolicy::HostOnly)
        };
        bar = bar.push(
            container(glyph_button(
                Icon::Share,
                policy_ink,
                14.0,
                i18n::t(lang, policy_key),
                Some(Message::Moderate(net::ModAction::SharePolicy(next))),
                tooltip::Position::Bottom,
                move |status| style::segment(tokens, status, host_only),
            ))
            .id(host_share_policy_id()),
        );
        if let Some(presenter) = meeting
            .live
            .as_ref()
            .and_then(|live| live.share.presenter.clone())
            .filter(|id| Some(id.as_str()) != app.me())
        {
            // A host may stop any other participant's share; a co-host only a
            // guest's, which is the rule the server enforces. Draw no button the
            // server would refuse.
            let is_host = app.my_role() == Some(Role::Host);
            let presenter_is_guest = app
                .roster
                .iter()
                .find(|e| e.participant_id == presenter)
                .is_some_and(|e| e.role == "guest");
            if is_host || presenter_is_guest {
                let name = meeting
                    .live
                    .as_ref()
                    .and_then(|live| live.layout.name_for(&presenter))
                    .filter(|name| !name.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| presenter.clone());
                let stop = glyph_button(
                    Icon::Close,
                    iced::Color::WHITE,
                    14.0,
                    &i18n::fill(i18n::t(lang, K::RoomStopPresenter), &[("name", name)]),
                    Some(Message::Moderate(net::ModAction::StopShare(presenter))),
                    tooltip::Position::Bottom,
                    // Stopping someone's share is a danger action: the bright
                    // signal red face, not the indigo selection state.
                    move |status| style::filled(tokens, status),
                );
                bar = bar.push(container(stop).id(host_stop_presenter_id()));
            }
        }
    }
    Some(bar.into())
}

/// The header network chip's label and dot colour (W2-L16): a terminal
/// failure outranks the estimator's word, reconnecting carries its attempt,
/// Good/Fair/Poor carry the numeric metrics suffix; Reconnecting and
/// Disconnected stay plain (metrics are not trustworthy mid-reconnect).
fn net_chip_label(app: &App, lang: Lang, tokens: Tokens) -> (String, [u8; 3]) {
    if app.reconnect_failed {
        return (i18n::t(lang, K::NetDisconnected).to_string(), tokens.danger);
    }
    let suffix = metrics_suffix(app.net_rtt_ms, app.net_loss_pct);
    match app.net_quality {
        NetQuality::Good => (
            format!("{}{suffix}", i18n::t(lang, K::NetGood)),
            tokens.text,
        ),
        NetQuality::Fair => (
            format!("{}{suffix}", i18n::t(lang, K::NetFair)),
            tokens.text_muted,
        ),
        NetQuality::Poor => (
            format!("{}{suffix}", i18n::t(lang, K::NetPoor)),
            tokens.text_muted,
        ),
        NetQuality::Reconnecting => (
            i18n::fill(
                i18n::t(lang, K::NetReconnecting),
                &[("attempt", app.reconnect_attempt.unwrap_or(0).to_string())],
            ),
            tokens.danger,
        ),
        NetQuality::Disconnected => (i18n::t(lang, K::NetDisconnected).to_string(), tokens.danger),
    }
}

/// The localized status key for a camera supervisor state. A healthy
/// `Running` camera has **no** status line (the old English "camera on" was
/// stray chrome); every abnormal/transient state names itself in the user's
/// language instead.
pub(crate) fn camera_state_key(state: CameraState) -> Option<K> {
    match state {
        CameraState::Running => None,
        CameraState::Off => Some(K::RoomCamStateOff),
        CameraState::Opening => Some(K::RoomCamStateOpening),
        CameraState::Lost => Some(K::RoomCamStateLost),
        CameraState::Retrying => Some(K::RoomCamStateRetrying),
        CameraState::Paused => Some(K::RoomCamStatePaused),
        CameraState::Stopped => Some(K::RoomCamStateStopped),
    }
}

/// Whether the estimator's word is the weak state, for the detail line.
fn net_is_weak(app: &App) -> bool {
    !app.reconnect_failed
        && !matches!(
            app.net_quality,
            NetQuality::Good | NetQuality::Reconnecting | NetQuality::Disconnected
        )
}

/// The one top-most overlay layer, composed after the stage (and after
/// the whiteboard sheet when it is up) in *both* the fullscreen-presenting
/// and the windowed layouts, so no overlay — reaction picker, device or
/// share picker, settings — can ever sit under the Stage. One overlay at a
/// time, in the standing precedence: settings, devices, reactions, share.
/// The whiteboard's own toolbar/text field ride inside the sheet itself,
/// below this layer, so a picker opening over the board still wins.
fn overlay_layer<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    audio_available: bool,
) -> Option<Element<'a, Message>> {
    // The room switch owns the screen while it runs: nothing behind it may be
    // pressed (the message handlers guard the controls too), and the manager
    // is meaningless mid-move.
    if app.breakout.overlay_visible() {
        return Some(breakout_transition_overlay(tokens, lang, app));
    }
    if app.settings_open {
        return Some(crate::screens::settings::view(app, tokens));
    }
    if app.devices_open {
        return Some(device_picker(tokens, lang, app));
    }
    if app.reactions_picker_open {
        return Some(reaction_picker_overlay(tokens, lang));
    }
    match app.screen_share.as_ref() {
        Some(screen)
            if app.share_picker_open && screen.control && !screen.sharing && !screen.claiming =>
        {
            Some(share_picker(
                tokens,
                lang,
                app.share_audio_enabled,
                audio_available,
                &app.share_targets,
                &app.share_tabs,
                app.share_tabs_loading,
            ))
        }
        // The viewer's annotation toolbar sits under the modals: a viewer of a
        // live share sees the tools (or the view-only pill), but any open
        // modal still owns the layer. The breakout manager is one of those
        // modals, drawn here so Settings/Devices opened from the manager's
        // header still win.
        _ => {
            if app.breakout.manager_open {
                Some(breakout_manager(tokens, lang, app))
            } else if app.ann.active
                && !app.ann.is_presenter()
                && !app.wb.open
                && !(app.window_fullscreen && app.stage_hud.idle)
            {
                Some(ann_viewer_toolbar(tokens, lang, app))
            } else {
                None
            }
        }
    }
}

/// The whiteboard's dot matrix: the prototype's 22x22 `--wb-dot` grid on the
/// board's paper. A texture only — it paints dots and takes no pointer input,
/// so every press still lands on the canvas under it.
struct DotGrid {
    ink: iced::Color,
}

impl<Message> canvas::Program<Message> for DotGrid {
    // The matrix is static, so it is drawn once per sheet size and reused:
    // rebuilding nine hundred circles every frame would be pure waste.
    type State = canvas::Cache;

    fn draw(
        &self,
        state: &canvas::Cache,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        // The grid pitch and the dot radius, from the prototype's
        // `background-size: 22px 22px` with a 2.2 px dot.
        const STEP: f32 = 22.0;
        const RADIUS: f32 = 1.1;
        vec![state.draw(renderer, bounds.size(), |frame| {
            // One path for every dot: a few hundred circles filled in one call
            // rather than one draw each.
            let dots = canvas::Path::new(|builder| {
                let mut y = STEP / 2.0;
                while y < bounds.height {
                    let mut x = STEP / 2.0;
                    while x < bounds.width {
                        builder.circle(iced::Point::new(x, y), RADIUS);
                        x += STEP;
                    }
                    y += STEP;
                }
            });
            frame.fill(&dots, self.ink);
        })]
    }
}

/// The whiteboard sheet, centred in the main stage over whatever is behind
/// it (camera grid, or a peer's Stage a host opened the board over): the
/// 16:9 canvas with its floating toolbar and inline text field, the compact
/// page filmstrip under it, and the export toast when one is showing.
fn whiteboard_sheet<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let wb = &app.wb;
    let canvas_widget = canvas::Canvas::new(crate::whiteboard::WhiteboardProgram::from_state(wb))
        .width(Length::Fill)
        .height(Length::Fill);
    let mut stack = Stack::new()
        .width(Length::Fill)
        .height(Length::Fill)
        .push(canvas_widget);
    // The dot matrix over the board's paper. It is drawn above the canvas
    // because the board paints its own white sheet (whiteboard.rs) and would
    // hide a layer beneath it; the dots are a texture that takes no input, so
    // every press still lands on the canvas under it.
    stack = stack.push(
        canvas::Canvas::new(DotGrid {
            ink: iced::Color::from_rgba8(9, 9, 11, 0.12),
        })
        .width(Length::Fill)
        .height(Length::Fill),
    );
    // The inline text field, offset to the click that opened it: this layer
    // measures the sheet (Responsive), fits the same 16:9 ContentRect the
    // canvas maps through, and pads the field to the normalised point. A
    // native TextInput, so IME/Unikey composition works; Enter submits
    // (on_submit), Esc cancels in the app's key guard, and the Cancel
    // button here is the same cancel for a pointer-only user.
    if let Some(edit) = &wb.text_edit {
        let input_layer: Element<'a, Message> = iced::widget::Responsive::new(move |avail| {
            let rect =
                openroom_client_core::canvas::ContentRect::whiteboard(avail.width, avail.height);
            let (sx, sy) = rect.norm_to_screen(edit.pos);
            let left = sx.min((avail.width - 270.0).max(0.0));
            let top = sy.min((avail.height - 44.0).max(0.0));
            let field = text_input(i18n::t(lang, K::WbTextPlaceholder), &edit.value)
                .id(wb_text_input_id())
                .width(Length::Fixed(230.0))
                .padding([size::S1, size::S2])
                .on_input(|value| Message::Whiteboard(WbMsg::TextInput(value)))
                .on_submit(Message::Whiteboard(WbMsg::TextSubmit));
            let cancel = button(text(i18n::t(lang, K::RoomRemoveCancel)).size(11))
                .padding([size::S1, size::S2])
                .on_press(Message::Whiteboard(WbMsg::TextCancel))
                .style(move |_, status| style::outlined(tokens, status));
            container(
                row![field, cancel]
                    .spacing(size::S1)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(iced::Padding {
                left,
                top,
                right: size::S1,
                bottom: size::S1,
            })
            .into()
        })
        .into();
        stack = stack.push(input_layer);
    }
    // The floating toolbar: tools, colours, thicknesses and board actions,
    // centred over the top of the sheet.
    stack = stack.push(
        container(whiteboard_toolbar(tokens, lang, app))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(size::S2)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(iced::alignment::Vertical::Top),
    );
    // The export toast, centred over the bottom: the full PNG path on
    // success, the failure sentence otherwise.
    if let Some(toast) = &wb.export_toast {
        let line = container(
            row![
                text(toast.clone()).size(11),
                button(text(i18n::t(lang, K::CommonDismiss)).size(11))
                    .padding([size::S1, size::S2])
                    .on_press(Message::Whiteboard(WbMsg::DismissToast))
                    .style(move |_, status| style::outlined(tokens, status)),
            ]
            .spacing(size::S2)
            .align_y(Alignment::Center),
        )
        .padding(size::S2)
        .style(move |_| style::card(tokens));
        stack = stack.push(
            container(line)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(size::S3)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(iced::alignment::Vertical::Bottom),
        );
    }
    let sheet = column![stack, whiteboard_filmstrip(tokens, lang, app)]
        .spacing(size::S2)
        .width(Length::Fill)
        .height(Length::Fill);
    container(container(sheet).id(whiteboard_sheet_id()))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(size::S3)
        .style(move |_| style::card(tokens))
        .into()
}

/// The whiteboard's floating toolbar: the seven tools, seven colour
/// swatches, S/M/L thickness presets, undo/redo, clear mine/page, the page
/// counter with its prev/next steppers, the owner/host allow-draw toggle,
/// PNG export, and the way back to the meeting (the dock is not drawn in
/// the fullscreen layout, so the sheet carries its own close).
fn whiteboard_toolbar<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let wb = &app.wb;
    let mut bar = row![].spacing(size::S1).align_y(Alignment::Center);
    // The single drawing toolbar for the sheet: the seven tools, six colours,
    // three widths, undo/redo/clear-mine, then the board actions (lock/export/
    // close). The floating pen dock is not drawn while the whiteboard is open,
    // so this pill is the one toolbar on the sheet. Every press reuses
    // `PenMsg`, whose handler mirrors the selection into `app.wb`.
    for tool in PenTool::ALL {
        let active = wb.tool == pen_tool_as_wb(tool);
        let ink = if active {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        bar = bar.push(
            container(tip(
                button(control_icon(pen_tool_icon(tool), ink, 13.0, 0.0))
                    .padding(size::S1)
                    .on_press(Message::Pen(PenMsg::Tool(tool)))
                    .style(move |_, status| {
                        if active {
                            style::selected(tokens, status)
                        } else {
                            style::segment(tokens, status, false)
                        }
                    }),
                i18n::t(lang, pen_tool_key(tool)),
                tooltip::Position::Bottom,
            ))
            .id(whiteboard_tool_id(tool)),
        );
    }
    for (index, swatch) in PenColor::ALL.iter().enumerate() {
        let active = wb.color_rgba == pen_color_as_wb(*swatch);
        bar = bar.push(
            container(
                button(text("●").size(10).color(swatch.resolve(tokens)))
                    .padding([size::S1, size::S1])
                    .on_press(Message::Pen(PenMsg::Color(*swatch)))
                    .style(move |_, status| {
                        if active {
                            style::selected(tokens, status)
                        } else {
                            style::segment(tokens, status, false)
                        }
                    }),
            )
            .id(whiteboard_color_id(index)),
        );
    }
    for preset in PenSize::ALL {
        let active = wb.width_bp == pen_size_as_wb(preset);
        let ink = if active {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        bar = bar.push(
            container(
                button(text(preset.label()).size(10).color(ink))
                    .padding([size::S1, size::S1])
                    .on_press(Message::Pen(PenMsg::Size(preset)))
                    .style(move |_, status| {
                        if active {
                            style::selected(tokens, status)
                        } else {
                            style::segment(tokens, status, false)
                        }
                    }),
            )
            .id(whiteboard_size_id(preset.label())),
        );
    }
    for (icon, key, msg, name) in [
        (Icon::Undo, K::WbUndo, PenMsg::Undo, "undo"),
        (Icon::Redo, K::WbRedo, PenMsg::Redo, "redo"),
        (Icon::Trash, K::WbClearMine, PenMsg::Clear, "clear-mine"),
    ] {
        bar = bar.push(
            container(tip(
                button(control_icon(icon, color(tokens.text), 13.0, 0.0))
                    .padding(size::S1)
                    .on_press(Message::Pen(msg))
                    .style(move |_, status| style::outlined(tokens, status)),
                i18n::t(lang, key),
                tooltip::Position::Bottom,
            ))
            .id(whiteboard_id(name)),
        );
    }
    // The board-level actions stay at the end of the same pill. Lock is a
    // toggle: the lock glyph is filled while drawing is closed.
    if crate::whiteboard::is_privileged(app) {
        let locked = !wb.allow_draw;
        let ink = if locked {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        bar = bar.push(
            container(tip(
                button(control_icon(Icon::Lock, ink, 13.0, 0.0))
                    .padding(size::S1)
                    .on_press(Message::Whiteboard(WbMsg::SetAllowDraw(locked)))
                    .style(move |_, status| style::segment(tokens, status, locked)),
                i18n::t(lang, K::WbLock),
                tooltip::Position::Bottom,
            ))
            .id(whiteboard_id("lock")),
        );
    }
    bar = bar.push(
        container(tip(
            button(control_icon(Icon::ExportPng, color(tokens.text), 13.0, 0.0))
                .padding(size::S1)
                .on_press(Message::Whiteboard(WbMsg::ExportPng))
                .style(move |_, status| style::outlined(tokens, status)),
            i18n::t(lang, K::WbExportPng),
            tooltip::Position::Bottom,
        ))
        .id(whiteboard_id("export")),
    );
    bar = bar.push(
        container(tip(
            button(control_icon(Icon::Close, color(tokens.text), 13.0, 0.0))
                .padding(size::S1)
                .on_press(Message::Whiteboard(WbMsg::Toggle))
                .style(move |_, status| style::outlined(tokens, status)),
            i18n::t(lang, K::CommonClose),
            tooltip::Position::Bottom,
        ))
        .id(whiteboard_id("close")),
    );
    container(bar)
        .id(whiteboard_id("toolbar"))
        .padding(size::S1)
        .style(move |_| style::glass_pill(tokens))
        .into()
}

/// The floating pager under the sheet: Prev, the page counter, Next, Add page,
/// the numbered page thumbs and the two clear actions, in the prototype's glass
/// `.wb-pager` pill centred at the bottom of the board.
fn whiteboard_filmstrip<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let wb = &app.wb;
    let active = usize::from(wb.active_page);
    let count = usize::from(wb.page_count);
    let mut bar = row![].spacing(size::S1).align_y(Alignment::Center);
    bar = bar.push(
        container(tip(
            button(control_icon(Icon::Prev, color(tokens.text), 13.0, 0.0))
                .padding(size::S1)
                .on_press(Message::Whiteboard(WbMsg::SelectPage(
                    active.saturating_sub(1) as u8,
                )))
                .style(move |_, status| style::dock_button(tokens, status, true)),
            i18n::t(lang, K::GalleryPrev),
            tooltip::Position::Top,
        ))
        .id(whiteboard_id("prev")),
    );
    bar = bar.push(
        text(i18n::fill(
            i18n::t(lang, K::WbPageOf),
            &[
                ("page", (active + 1).to_string()),
                ("total", count.to_string()),
            ],
        ))
        .size(12),
    );
    bar = bar.push(
        container(tip(
            button(control_icon(Icon::Next, color(tokens.text), 13.0, 0.0))
                .padding(size::S1)
                .on_press(Message::Whiteboard(WbMsg::SelectPage(
                    (active + 1).min(count.saturating_sub(1)) as u8,
                )))
                .style(move |_, status| style::dock_button(tokens, status, true)),
            i18n::t(lang, K::GalleryNext),
            tooltip::Position::Top,
        ))
        .id(whiteboard_id("next")),
    );
    bar = bar.push(iced::widget::Space::new().width(Length::Fixed(size::S2)));
    for page in 0..wb.page_count {
        let is_active = page == wb.active_page;
        bar = bar.push(
            container(
                button(text((page + 1).to_string()).size(11))
                    .padding([size::S1, size::S2])
                    .on_press(Message::Whiteboard(WbMsg::SelectPage(page)))
                    .style(move |_, status| style::segment(tokens, status, is_active)),
            )
            .id(whiteboard_page_id(page)),
        );
    }
    if wb.page_count < openroom_proto::canvas::MAX_WHITEBOARD_PAGES {
        bar = bar.push(
            container(tip(
                button(control_icon(Icon::Plus, color(tokens.text), 13.0, 0.0))
                    .padding(size::S1)
                    .on_press(Message::Whiteboard(WbMsg::AddPage))
                    .style(move |_, status| style::outlined(tokens, status)),
                i18n::t(lang, K::WbAddPage),
                tooltip::Position::Top,
            ))
            .id(whiteboard_id("add-page")),
        );
    }
    bar = bar.push(iced::widget::Space::new().width(Length::Fixed(size::S2)));
    // Page-level actions only: Clear mine moved into the single toolbar over
    // the sheet so the board does not offer two Clear-mine controls.
    bar = bar.push(
        container(tip(
            button(control_icon(Icon::Eraser, color(tokens.text), 13.0, 0.0))
                .padding(size::S1)
                .on_press(Message::Whiteboard(WbMsg::ClearPage))
                .style(move |_, status| style::outlined(tokens, status)),
            i18n::t(lang, K::WbClearPage),
            tooltip::Position::Top,
        ))
        .id(whiteboard_id("clear-page")),
    );
    container(
        container(bar)
            .padding([size::S1, size::S2])
            .style(move |_| style::glass_pill(tokens))
            .id(whiteboard_id("pager")),
    )
    .width(Length::Fill)
    .align_x(iced::alignment::Horizontal::Center)
    .into()
}

/// The viewer's annotation toolbar over the Stage: tool, colour and width
/// picks, undo/redo/clear-mine, and the inline text field while the Text tool
/// has an edit open. A viewer without drawing rights sees a "View only" pill
/// (and any status the layer set, e.g. a mid-stroke revoke) instead of tools.
///
/// It reuses the whiteboard's palette, width presets and style helpers rather
/// than the sheet's own toolbar (which is written against `WbState`); the
/// labels are the same i18n keys, and the status line is a catalogue key the
/// layer stores, rendered here in the current language.
///
/// The bar is the prototype's flat indigo (`#4655D5`) with white ink and no
/// border or shadow of its own ([`style::ann_bar`]), and it is draggable: the
/// grip band across its top moves it, clamped into the Stage, and the place is
/// kept for the session (`App::ann_bar_place`).
fn ann_viewer_toolbar<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    ann_toolbar_layer(tokens, lang, app)
}

/// The bar's card itself: the tools, colours, widths and actions on the indigo
/// face.
fn ann_toolbar_card<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let ann = &app.ann;
    let mut bar = row![].spacing(size::S1).align_y(Alignment::Center);
    if !ann.allow_viewers {
        bar = bar.push(
            text(i18n::t(lang, K::WbViewOnly))
                .size(11)
                .color(iced::Color::WHITE),
        );
        if let Some(status) = ann.status {
            bar = bar.push(
                text(i18n::t(lang, status))
                    .size(11)
                    .color(iced::Color::WHITE),
            );
        }
    } else {
        for tool in WbTool::ALL {
            let pressed = ann.tool == tool;
            bar = bar.push(tip(
                button(control_icon(
                    wb_tool_icon(tool),
                    iced::Color::WHITE,
                    14.0,
                    0.0,
                ))
                .padding(size::S1)
                .on_press(Message::Ann(AnnMsg::Tool(tool)))
                .style(move |_, status| style::ann_segment(status, pressed)),
                i18n::t(lang, tool.label_key()),
                tooltip::Position::Top,
            ));
        }
        bar = bar.push(iced::widget::Space::new().width(Length::Fixed(size::S2)));
        for rgba in crate::whiteboard::WB_COLORS {
            let selected = ann.color_rgba == rgba;
            bar = bar.push(
                button(
                    text("\u{25CF}")
                        .size(16)
                        .color(crate::whiteboard::color_from_rgba(rgba)),
                )
                .padding([0, size::S1 as u16])
                .on_press(Message::Ann(AnnMsg::Color(rgba)))
                .style(move |_, status| style::ann_segment(status, selected)),
            );
        }
        bar = bar.push(iced::widget::Space::new().width(Length::Fixed(size::S2)));
        for bp in crate::whiteboard::WIDTH_PRESETS_BP {
            let pressed = ann.width_bp == bp;
            bar = bar.push(
                button(text(bp.to_string()).size(11))
                    .padding([size::S1, size::S2])
                    .on_press(Message::Ann(AnnMsg::Width(bp)))
                    .style(move |_, status| style::ann_segment(status, pressed)),
            );
        }
        bar = bar.push(iced::widget::Space::new().width(Length::Fixed(size::S2)));
        for (key, icon, msg) in [
            (K::WbUndo, Icon::Undo, AnnMsg::Undo),
            (K::WbRedo, Icon::Redo, AnnMsg::Redo),
            (K::WbClearMine, Icon::Trash, AnnMsg::ClearMine),
        ] {
            bar = bar.push(tip(
                button(control_icon(icon, iced::Color::WHITE, 14.0, 0.0))
                    .padding(size::S1)
                    .on_press(Message::Ann(msg))
                    .style(move |_, status| style::ann_segment(status, false)),
                i18n::t(lang, key),
                tooltip::Position::Top,
            ));
        }
        if let Some(edit) = &ann.text_edit {
            bar = bar.push(
                text_input(i18n::t(lang, K::WbTextPlaceholder), &edit.value)
                    .id(ann_text_input_id())
                    .width(Length::Fixed(180.0))
                    .padding([size::S1, size::S2])
                    .on_input(|value| Message::Ann(AnnMsg::TextInput(value)))
                    .on_submit(Message::Ann(AnnMsg::TextSubmit)),
            );
            bar = bar.push(tip(
                button(control_icon(Icon::Close, iced::Color::WHITE, 14.0, 0.0))
                    .padding(size::S1)
                    .on_press(Message::Ann(AnnMsg::TextCancel))
                    .style(move |_, status| style::ann_segment(status, false)),
                i18n::t(lang, K::RoomRemoveCancel),
                tooltip::Position::Top,
            ));
        }
        if let Some(status) = ann.status {
            bar = bar.push(
                text(i18n::t(lang, status))
                    .size(11)
                    .color(iced::Color::WHITE),
            );
        }
    }
    container(bar)
        // The grip band stays empty: the drag handle is the top strip of the
        // card, and no control may sit under it.
        .padding(iced::Padding {
            top: ANN_GRIP_H,
            right: size::S2,
            bottom: size::S1,
            left: size::S2,
        })
        .max_width(ANN_CARD_MAX_W)
        .style(move |_| style::ann_bar(tokens))
        .id(ann_bar_id())
        .into()
}

/// The `widget::Id` of the annotation toolbar's card, so a headless test can
/// read where it was placed and drive its grip.
pub(crate) fn ann_bar_id() -> iced::widget::Id {
    iced::widget::Id::from("ann-bar")
}

/// How far above the window's bottom edge the dock region reaches: the dock's
/// height plus a margin. The default seat clamps above this reserve and the
/// non-overlap tests check it too.
const ANN_TOOLBAR_DOCK_CLEARANCE: f32 = 96.0;

/// The meeting header band's bottom (window chrome plus the room-heading row
/// and the right-hand status/network pill), in the annotation layer's Stage
/// coordinates. The default seat starts below it so the bar never opens over
/// the heading or the status pill.
pub(crate) const ANN_HEADER_H: f32 = 54.0;
/// The gap kept between that header band and the default seat (>= 10 px).
pub(crate) const ANN_HEADER_GAP: f32 = 10.0;
/// The default top: header bottom + gap, 64 px.
pub(crate) const ANN_DEFAULT_TOP: f32 = ANN_HEADER_H + ANN_HEADER_GAP;
/// The right-hand status/network pill's own band in tests: top-right corner.
#[cfg(test)]
pub(crate) const ANN_STATUS_PILL_W: f32 = 260.0;

/// The annotation bar's grip band: the top strip of the card a drag starts on.
/// The card pads its controls below it, so the band is never over a button.
const ANN_GRIP_H: f32 = 14.0;

/// The widest the annotation bar draws (the card's `max_width`) and the
/// tallest it can be. The drag clamp treats them as the card's size: they are
/// upper bounds, so a narrower bar is clamped conservatively and the whole bar
/// always stays inside the Stage.
const ANN_CARD_MAX_W: f32 = 720.0;
const ANN_CARD_MAX_H: f32 = 52.0;

/// Where the floating annotation bar was last dragged to, kept on the `App`
/// for the session: the toolbar outlives share sessions and window resizes, so
/// a viewer who moves it out of the picture's way does not repeat it. `pos` is
/// the card's top-left in the Stage's coordinates; `None` is the default seat.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AnnBarPlace {
    pub(crate) pos: Option<iced::Point>,
    /// The Stage the bar was last laid out in: a drag that leaves the grip
    /// canvas still clamps into the space actually on screen.
    pub(crate) avail: Option<iced::Size>,
}

/// The furthest top-left a bar of at most [`ANN_CARD_MAX_W`] x
/// [`ANN_CARD_MAX_H`] may take in a Stage of `avail`.
fn ann_bar_clamp_max(avail: iced::Size) -> iced::Point {
    iced::Point::new(
        (avail.width - avail.width.min(ANN_CARD_MAX_W)).max(0.0),
        (avail.height - ANN_CARD_MAX_H).max(0.0),
    )
}

/// The bar's default seat in a Stage of `avail`: centred horizontally below the
/// meeting header/status band (header bottom + a 10 px gap), clamped above the
/// dock/foot reserve. The foot of the Stage is where the dock, the camera strip
/// and the call controls live, and the top band is the room heading and the
/// right-hand status pill, so this clears both without covering either.
fn ann_bar_default_place(avail: iced::Size) -> iced::Point {
    let max_y = (avail.height - ANN_CARD_MAX_H - ANN_TOOLBAR_DOCK_CLEARANCE).max(0.0);
    iced::Point::new(
        ((avail.width - avail.width.min(ANN_CARD_MAX_W)) / 2.0).max(0.0),
        ANN_DEFAULT_TOP.min(max_y).max(0.0),
    )
}

/// The bar's top-left for a Stage of `avail` from the app-held placement: the
/// position it was dragged to (clamped into the Stage, so a stored position
/// from a larger window cannot put it off screen), or its default seat. Pure
/// over the stored place; the view never mutates the model.
pub(crate) fn ann_bar_place_in(place: &AnnBarPlace, avail: iced::Size) -> iced::Point {
    match place.pos {
        Some(pos) => ann_bar_clamp_place(pos, avail),
        None => ann_bar_default_place(avail),
    }
}

/// A stored top-left clamped into a Stage of `avail`: a position kept from a
/// larger window can never strand the bar off screen.
fn ann_bar_clamp_place(pos: iced::Point, avail: iced::Size) -> iced::Point {
    let max = ann_bar_clamp_max(avail);
    iced::Point::new(pos.x.clamp(0.0, max.x), pos.y.clamp(0.0, max.y))
}

/// A drag's new top-left: `origin + (at - anchor)`, clamped into a Stage of
/// `avail`. `at` and `anchor` are window space while `origin` is Stage space,
/// but a delta is the same in both (the Stage is offset, never scaled), so the
/// pointer's travel adds straight to the card's origin.
fn ann_bar_drag_place(
    origin: iced::Point,
    anchor: iced::Point,
    at: iced::Point,
    avail: iced::Size,
) -> iced::Point {
    let max = ann_bar_clamp_max(avail);
    iced::Point::new(
        (origin.x + at.x - anchor.x).clamp(0.0, max.x),
        (origin.y + at.y - anchor.y).clamp(0.0, max.y),
    )
}

/// Follow a global pointer move for an in-flight bar drag and store the new
/// top-left on the app. A no-op when no drag is running.
pub(crate) fn ann_bar_drag_to(app: &mut App, at: iced::Point) {
    let Some(drag) = app.ann_drag else {
        return;
    };
    let avail = app.ann_bar_place.avail.unwrap_or(iced::Size::ZERO);
    let next = ann_bar_drag_place(drag.origin, drag.anchor, at, avail);
    app.ann_bar_place.pos = Some(next);
}

/// Drop the bar's in-flight drag: a release, a cancel or a lost focus.
pub(crate) fn ann_bar_drag_end(drag: &mut Option<crate::pen::DragState>) {
    *drag = None;
}

/// Whether the grip owns the pointer between events. The drag itself lives on
/// the app (`App::ann_drag`), so it survives the pointer leaving this canvas.
#[derive(Debug, Default)]
struct AnnBarGripState {
    on: bool,
}

/// The annotation bar's drag grip: an invisible full-Stage layer above the
/// toolbar. It claims the pointer only on the bar's top band, so a press
/// anywhere else falls through to the controls under it; a press on the band
/// anchors the drag ([`StageMsg::AnnBarDragStart`]) and the app follows the
/// pointer globally from then on.
struct AnnBarGrip {
    at: iced::Point,
    width: f32,
    /// The Stage size the bar was laid out in, carried with the drag start so
    /// the app clamps against the space actually on screen.
    avail: iced::Size,
}

impl AnnBarGrip {
    /// Whether a point is on the bar's grip band.
    fn on_grip(&self, at: iced::Point) -> bool {
        at.x >= self.at.x
            && at.x <= self.at.x + self.width
            && at.y >= self.at.y
            && at.y <= self.at.y + ANN_GRIP_H
    }
}

impl canvas::Program<Message> for AnnBarGrip {
    type State = AnnBarGripState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: iced::Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let canvas::Event::Mouse(mouse_event) = event else {
            return None;
        };
        match mouse_event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let at = cursor.position_in(bounds)?;
                if !self.on_grip(at) {
                    return None;
                }
                state.on = true;
                // Window space: the drag is followed globally from here on,
                // so its anchor must not be relative to this canvas.
                let anchor = cursor.position().unwrap_or_default();
                Some(
                    canvas::Action::publish(Message::Stage(StageMsg::AnnBarDragStart(
                        anchor, self.avail,
                    )))
                    .and_capture(),
                )
            }
            // The move itself is handled by the app's global pointer
            // subscription, which keeps the drag alive past this canvas; the
            // grip only holds the capture so the Stage under it stays still.
            mouse::Event::CursorMoved { .. } if state.on => Some(canvas::Action::capture()),
            // A release only belongs to the grip if the press did: capturing
            // every release would swallow ordinary clicks on the bar below.
            mouse::Event::ButtonReleased(mouse::Button::Left) if state.on => {
                state.on = false;
                Some(canvas::Action::publish(Message::Stage(StageMsg::AnnBarDragEnd)).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        _renderer: &iced::Renderer,
        _theme: &iced::Theme,
        _bounds: iced::Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        // Invisible: the card is the bar; this layer only claims the grip band.
        Vec::new()
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: iced::Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        match cursor.position_in(bounds) {
            Some(at) if self.on_grip(at) => mouse::Interaction::Grab,
            _ => mouse::Interaction::None,
        }
    }
}

/// Place the annotation toolbar card in its layer: at the kept drag position,
/// with the grip layer over it. `Responsive` because both the clamp and the
/// grip band are stated in the space the Stage actually got, not the window's.
fn ann_toolbar_layer<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    iced::widget::Responsive::new(move |avail| {
        let at = ann_bar_place_in(&app.ann_bar_place, avail);
        let width = avail.width.min(ANN_CARD_MAX_W);
        Stack::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(
                container(ann_toolbar_card(tokens, lang, app))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(iced::Padding {
                        top: at.y,
                        right: 0.0,
                        bottom: 0.0,
                        left: at.x,
                    })
                    .align_x(iced::alignment::Horizontal::Left)
                    .align_y(iced::alignment::Vertical::Top),
            )
            .push(
                canvas::Canvas::new(AnnBarGrip { at, width, avail })
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .into()
    })
    .into()
}

/// Whether the local ink layer should be mounted: a meeting, the pen armed,
/// and nothing else owning the Stage. The pen never draws under a modal, a
/// picker or the whiteboard sheet - those consume (or deserve) the clicks,
/// and a layer mounted under them would catch what they do not.
pub(crate) fn pen_mounted(app: &App) -> bool {
    app.meeting.is_some()
        && app.pen.armed
        && !app.wb.open
        && !app.settings_open
        && !app.devices_open
        && !app.share_picker_open
        && !app.reactions_picker_open
        && !app.breakout.manager_open
}

/// The Stage's brushed liquid-metal backdrop, behind every tile and control.
fn stage_backdrop<'a>(tokens: Tokens) -> Element<'a, Message> {
    canvas::Canvas::new(crate::stage_backdrop::StageBackdrop {
        tokens,
        now_ms: crate::app::reaction_now_ms(),
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

// -- the always-on pen ------------------------------------------------------

/// The Stage width the floating pen dock may occupy: the space the Stage
/// actually got, less the side drawer's reserved column (its 344 px card, its
/// right inset and the row spacing) whenever the drawer is open. Fullscreen
/// has no drawer reserve.
fn pen_dock_bounds(avail: iced::Size, drawer_open: bool) -> iced::Size {
    let reserve = if drawer_open {
        DRAWER_W + size::S3 * 2.0
    } else {
        0.0
    };
    iced::Size::new((avail.width - reserve).max(0.0), avail.height)
}

/// The pen dock's clamped top-left for `pos` inside `bounds`: never off the
/// Stage and never into the open drawer's column.
fn pen_dock_place(pos: iced::Point, bounds: iced::Size, dock_height: f32) -> iced::Point {
    iced::Point::new(
        pos.x.clamp(0.0, (bounds.width - DOCK_W).max(0.0)),
        pos.y.clamp(0.0, (bounds.height - dock_height).max(0.0)),
    )
}

/// The floating pen dock over the Stage, as a Stack layer. The model owns the
/// position; this clamps it to the effective Stage bounds (the drawer reserve
/// excluded), so a drag or a resize can never strand the dock off-screen or
/// over the drawer's Chat composer. A fullscreen Stage has a single HUD surface
/// (which carries the inline pen strip), so the floating dock is not drawn
/// there; a fullscreen window showing the camera grid is still the windowed
/// layout and keeps the floating dock. An open whiteboard has its own single
/// toolbar over the sheet.
fn pen_layer<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    fullscreen_stage: bool,
) -> Element<'a, Message> {
    // The dock exists only while the pen is armed, and not while the
    // fullscreen Stage HUD or the whiteboard sheet owns the stage.
    if !app.pen.armed || app.wb.open || fullscreen_stage {
        return iced::widget::Space::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
    }
    iced::widget::Responsive::new(move |avail| {
        let bounds = pen_dock_bounds(avail, app.panel.is_some());
        let pen = &app.pen;
        let at = pen_dock_place(pen.pos, bounds, pen.dock_height());
        container(pen_dock(tokens, lang, pen, bounds))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(iced::Padding {
                left: at.x,
                top: at.y,
                right: 0.0,
                bottom: 0.0,
            })
            .align_x(iced::alignment::Horizontal::Left)
            .align_y(iced::alignment::Vertical::Top)
            .into()
    })
    .into()
}

/// The pen dock itself: a draggable grip, the fold control, the seven tools,
/// three thicknesses, six swatches, undo/redo and clear. Every control is a
/// normal iced button (no custom hit-testing); only the grip is a canvas,
/// because a drag is a stream of positions rather than one press.
fn pen_dock<'a>(
    tokens: Tokens,
    lang: Lang,
    pen: &'a PenState,
    bounds: iced::Size,
) -> Element<'a, Message> {
    let grip = Stack::new()
        .width(Length::Fill)
        .height(Length::Fixed(26.0))
        .push(
            canvas::Canvas::new(GripProgram {
                armed: pen.armed,
                bounds,
            })
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .push(
            container(
                button(text(if pen.folded { "+" } else { "-" }).size(11))
                    .padding([0.0, size::S1])
                    .on_press(Message::Pen(PenMsg::Fold))
                    .style(move |_, status| style::quiet(tokens, status)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Right)
            .align_y(iced::alignment::Vertical::Center),
        );

    let mut body = column![].spacing(size::S1).width(Length::Fill);
    if !pen.folded {
        // The prototype's 2-column icon grid: a tool is a glyph, its name is
        // the tooltip, and the active one is the lacquer pill.
        for pair in PenTool::ALL.chunks(2) {
            let mut line = row![].spacing(size::S1).width(Length::Fill);
            for tool in pair {
                line = line.push(
                    container(pen_tool_button(tokens, lang, pen, *tool))
                        .id(pen_tool_id(*tool))
                        .width(Length::FillPortion(1))
                        .align_x(iced::alignment::Horizontal::Center),
                );
            }
            if pair.len() == 1 {
                line = line.push(iced::widget::Space::new().width(Length::FillPortion(1)));
            }
            body = body.push(line);
        }
        let mut sizes = row![].spacing(size::S1).width(Length::Fill);
        for preset in PenSize::ALL {
            sizes = sizes.push(
                button(text(preset.label()).size(10))
                    .width(Length::Fill)
                    .padding([size::S1, 0.0])
                    .on_press(Message::Pen(PenMsg::Size(preset)))
                    .style(move |_, status| style::segment(tokens, status, pen.size == preset)),
            );
        }
        body = body.push(sizes);
        // Six swatches, three to a row: the dock is 72 px of usable width.
        for chunk in PenColor::ALL.chunks(3) {
            let mut line = row![].spacing(size::S1).width(Length::Fill);
            for swatch in chunk {
                line = line.push(
                    button(text("●").size(12).color(swatch.resolve(tokens)))
                        .width(Length::Fill)
                        .padding(0.0)
                        .on_press(Message::Pen(PenMsg::Color(*swatch)))
                        .style(move |_, status| {
                            style::segment(tokens, status, pen.color == *swatch)
                        }),
                );
            }
            body = body.push(line);
        }
        let mut actions = row![].spacing(size::S1).width(Length::Fill);
        for (name, key, msg) in [
            (crate::ui::icons::Icon::Undo, K::WbUndo, PenMsg::Undo),
            (crate::ui::icons::Icon::Redo, K::WbRedo, PenMsg::Redo),
            (crate::ui::icons::Icon::Trash, K::WbClearMine, PenMsg::Clear),
        ] {
            actions = actions.push(
                container(pen_icon_button(tokens, lang, name, key, msg, false))
                    .width(Length::FillPortion(1)),
            );
        }
        body = body.push(actions);
    }

    container(column![grip, body].spacing(size::S1).padding(size::S2))
        .id(pen_dock_id())
        .width(Length::Fixed(DOCK_W))
        .style(move |_| style::pen_dock(tokens))
        .into()
}

/// The pen dock, for the headless layout tests.
pub(crate) fn pen_dock_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-pen-dock")
}

/// The `widget::Id` of one pen tool button, so a test presses it by name.
pub(crate) fn pen_tool_id(tool: PenTool) -> iced::widget::Id {
    iced::widget::Id::from(format!("pen-tool-{}", tool.name()))
}

/// A pen glyph tinted for its button: white on the lacquer, the text ink on
/// chrome.
fn pen_icon(
    tokens: Tokens,
    name: crate::ui::icons::Icon,
    active: bool,
) -> iced::widget::svg::Svg<'static> {
    let ink = if active {
        color(tokens.on_indigo)
    } else {
        color(tokens.text)
    };
    crate::ui::icons::svg_icon(name, 15.0)
        .style(move |_, _| iced::widget::svg::Style { color: Some(ink) })
}

/// One tool button: icon only, its name in a floating tooltip. The prototype's
/// `.pd-grid` cell: a 32x32 square, the active tool on the lacquer pill with a
/// white glyph, every other on the quiet neutral.
fn pen_tool_button<'a>(
    tokens: Tokens,
    lang: Lang,
    pen: &'a PenState,
    tool: PenTool,
) -> Element<'a, Message> {
    let active = pen.armed && pen.tool == tool;
    let press = button(pen_icon(tokens, pen_tool_icon(tool), active))
        .width(Length::Fixed(32.0))
        .height(Length::Fixed(32.0))
        .padding(0.0)
        .on_press(Message::Pen(PenMsg::Tool(tool)))
        .style(move |_, status| {
            if active {
                style::selected(tokens, status)
            } else {
                style::segment(tokens, status, false)
            }
        });
    iced::widget::tooltip(
        press,
        text(i18n::t(lang, pen_tool_key(tool))).size(11),
        iced::widget::tooltip::Position::Right,
    )
    .into()
}

/// One pen action (undo/redo/clear): icon only, named by its tooltip.
fn pen_icon_button<'a>(
    tokens: Tokens,
    lang: Lang,
    name: crate::ui::icons::Icon,
    key: K,
    msg: PenMsg,
    active: bool,
) -> Element<'a, Message> {
    let press = button(pen_icon(tokens, name, active))
        .width(Length::Fill)
        .height(Length::Fixed(26.0))
        .padding(0.0)
        .on_press(Message::Pen(msg))
        .style(move |_, status| style::outlined(tokens, status));
    iced::widget::tooltip(
        press,
        text(i18n::t(lang, key)).size(11),
        iced::widget::tooltip::Position::Right,
    )
    .into()
}

/// The `widget::Id` of the compact pen strip inside the fullscreen HUD.
pub(crate) fn fullscreen_pen_strip_id() -> iced::widget::Id {
    iced::widget::Id::from("fullscreen-pen-strip")
}

/// The `widget::Id` of one fullscreen pen strip action (`pen-undo`,
/// `pen-redo`, `pen-clear`).
pub(crate) fn pen_action_id(name: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("fullscreen-{name}"))
}

/// The compact horizontal pen strip embedded in the fullscreen HUD: tools,
/// colours, widths and undo/redo/clear-mine wired to `PenMsg`. The floating
/// dock is never drawn in fullscreen, so this strip and the HUD bar are the
/// single floating surface there; it reuses the dock's tool ids.
fn fullscreen_pen_strip<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let pen = &app.pen;
    let mut bar = row![].spacing(size::S1).align_y(Alignment::Center);
    for tool in PenTool::ALL {
        let active = pen.armed && pen.tool == tool;
        let ink = if active {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        bar = bar.push(
            container(tip(
                button(control_icon(pen_tool_icon(tool), ink, 13.0, 0.0))
                    .padding(size::S1)
                    .on_press(Message::Pen(PenMsg::Tool(tool)))
                    .style(move |_, status| {
                        if active {
                            style::selected(tokens, status)
                        } else {
                            style::segment(tokens, status, false)
                        }
                    }),
                i18n::t(lang, pen_tool_key(tool)),
                tooltip::Position::Top,
            ))
            .id(pen_tool_id(tool)),
        );
    }
    for swatch in PenColor::ALL {
        let active = pen.color == swatch;
        bar = bar.push(
            button(text("●").size(10).color(swatch.resolve(tokens)))
                .padding([size::S1, size::S1])
                .on_press(Message::Pen(PenMsg::Color(swatch)))
                .style(move |_, status| {
                    if active {
                        style::selected(tokens, status)
                    } else {
                        style::segment(tokens, status, false)
                    }
                }),
        );
    }
    for preset in PenSize::ALL {
        let active = pen.size == preset;
        let ink = if active {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        bar = bar.push(
            button(text(preset.label()).size(10).color(ink))
                .padding([size::S1, size::S1])
                .on_press(Message::Pen(PenMsg::Size(preset)))
                .style(move |_, status| {
                    if active {
                        style::selected(tokens, status)
                    } else {
                        style::segment(tokens, status, false)
                    }
                }),
        );
    }
    for (icon, key, msg, name) in [
        (Icon::Undo, K::WbUndo, PenMsg::Undo, "pen-undo"),
        (Icon::Redo, K::WbRedo, PenMsg::Redo, "pen-redo"),
        (Icon::Trash, K::WbClearMine, PenMsg::Clear, "pen-clear"),
    ] {
        bar = bar.push(
            container(tip(
                button(control_icon(icon, color(tokens.text), 13.0, 0.0))
                    .padding(size::S1)
                    .on_press(Message::Pen(msg))
                    .style(move |_, status| style::outlined(tokens, status)),
                i18n::t(lang, key),
                tooltip::Position::Top,
            ))
            .id(pen_action_id(name)),
        );
    }
    container(bar)
        .id(fullscreen_pen_strip_id())
        .padding([size::S1, size::S2])
        .style(move |_| style::glass_pill(tokens))
        .into()
}

fn pen_tool_icon(tool: PenTool) -> crate::ui::icons::Icon {
    use crate::ui::icons::Icon;
    match tool {
        PenTool::Pen => Icon::Pen,
        PenTool::Highlighter => Icon::Highlighter,
        PenTool::Arrow => Icon::Arrow,
        PenTool::Rect => Icon::Rect,
        PenTool::Text => Icon::TextTool,
        PenTool::Laser => Icon::Laser,
        PenTool::Eraser => Icon::Eraser,
    }
}

/// The same glyph set for the whiteboard's tool enum: the two enums name the
/// same seven tools, so the toolbar and the pen dock cannot drift apart.
fn wb_tool_icon(tool: WbTool) -> Icon {
    match tool {
        WbTool::Pen => Icon::Pen,
        WbTool::Highlighter => Icon::Highlighter,
        WbTool::Arrow => Icon::Arrow,
        WbTool::Rect => Icon::Rect,
        WbTool::Text => Icon::TextTool,
        WbTool::Laser => Icon::Laser,
        WbTool::Eraser => Icon::Eraser,
    }
}

fn pen_tool_key(tool: PenTool) -> K {
    match tool {
        PenTool::Pen => K::WbPen,
        PenTool::Highlighter => K::WbHighlighter,
        PenTool::Arrow => K::WbArrow,
        PenTool::Rect => K::WbRect,
        PenTool::Text => K::WbTextTool,
        PenTool::Laser => K::WbLaser,
        PenTool::Eraser => K::WbEraser,
    }
}

/// The pen's inline text field, offset to the point that opened it on a
/// drawing surface of `width x height`. A native TextInput, so IME/Unikey
/// composition works; Enter submits, Esc cancels in the app's key guard, and
/// the Cancel button is the same cancel for a pointer-only user.
fn pen_text_field<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    width: f32,
    height: f32,
    aspect: Option<f32>,
) -> Option<Element<'a, Message>> {
    let edit = app.pen.text_edit.as_ref()?;
    // The field opens where the ink would land: inside the video content rect
    // on a share, anywhere on the Stage/gallery surface.
    let rect = openroom_client_core::canvas::ContentRect::fit_contain(
        width,
        height,
        aspect.unwrap_or(width.max(1.0) / height.max(1.0)),
    );
    let left = (rect.x + edit.at.x * rect.w).min((width - 270.0).max(0.0));
    let top = (rect.y + edit.at.y * rect.h).min((height - 44.0).max(0.0));
    let field = text_input(i18n::t(lang, K::WbTextPlaceholder), &edit.value)
        .id(pen_text_input_id())
        .width(Length::Fixed(230.0))
        .padding([size::S1, size::S2])
        .on_input(|value| Message::Pen(PenMsg::TextInput(value)))
        .on_submit(Message::Pen(PenMsg::TextSubmit));
    let cancel = button(text(i18n::t(lang, K::RoomRemoveCancel)).size(11))
        .padding([size::S1, size::S2])
        .on_press(Message::Pen(PenMsg::TextCancel))
        .style(move |_, status| style::outlined(tokens, status));
    Some(
        container(
            row![field, cancel]
                .spacing(size::S1)
                .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(iced::Padding {
            left,
            top,
            right: size::S1,
            bottom: size::S1,
        })
        .into(),
    )
}

pub fn view<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;

    let Some(meeting) = &app.meeting else {
        // The screen is only selected once a meeting exists; this is the honest
        // empty state rather than a panic.
        return frame(tokens, app, text(i18n::t(lang, K::GridTitle)).size(16));
    };

    let live = meeting.live.is_some();
    let show_stats = app.show_stats;
    // This client's own share, for the Stage: the banner's own words and the
    // preview's safety both depend on it.
    let local = LocalShare {
        sharing: app
            .screen_share
            .as_ref()
            .is_some_and(|screen| screen.sharing),
        excluded: app.capture_excluded,
    };

    if app.window_fullscreen && stage_is_up(meeting, local) {
        // A fullscreen Stage *is* the window. The header, the participant and
        // camera lines, the camera strip (inside `stage`) and the dock are all
        // chrome: leaving them on screen is what made the fullscreen control a
        // relabelled button with nothing behind it. The Stage keeps one compact
        // row - the presenter, the fits, and the way out - floating over the
        // picture, and Esc is the same way out (`app::on_key`).
        //
        // Gated on a Stage actually being on screen - a subscribed share, a
        // running local share (even before its preview exists: the waiting
        // card says why), or either's waiting state - not on a decoded
        // picture. A window that is still fullscreen when the share ends (or
        // before the first layout arrives) draws the windowed layout rather
        // than a bare grid with no control on it. `media::Event::Share`
        // restores the mode on the same edge.
        // The overlay layer is composed *after* the Stage here too, as one
        // top-most Stack layer over both layouts: returning the Stage alone
        // is what occluded the reaction picker (and would occlude the
        // whiteboard and every device/share picker) while presenting.
        //
        // The field behind the picture is pure #000000, not the brushed
        // backdrop: a fullscreen Stage letterboxes (zero-crop, `Contain`), and
        // the shader paints those bars black - the page behind them must be
        // the same black field, not metal showing as a frame around the
        // picture.
        let mut stack = Stack::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(
                container(iced::widget::Space::new())
                    .id(fullscreen_field_id())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(move |_| style::blackout()),
            )
            .push(stage(tokens, lang, app, meeting, true, local));
        if app.wb.open {
            stack = stack.push(whiteboard_sheet(tokens, lang, app));
        }
        stack = stack.push(pen_layer(tokens, lang, app, true));
        if let Some(banner) = &app.notice {
            stack = stack.push(crate::screens::notice_layer(tokens, lang, banner));
        }
        let audio_available = app.share_audio.as_ref().is_some_and(|r| r.available);
        if let Some(overlay) = overlay_layer(tokens, lang, app, audio_available) {
            stack = stack.push(overlay);
        }
        return crate::screens::page(tokens, stack);
    }

    // One line: what this screen is, and the opt-in for the numbers. The page's
    // own description, the running numbers and the decode report live behind
    // `Stats`, because six lines of counters took a third of the window from the
    // Stage on every launch.
    let mut top = row![
        text(i18n::t(
            lang,
            if live { K::GridLiveTitle } else { K::GridTitle }
        ))
        .size(15)
    ]
    .spacing(size::S3)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    top = top.push(iced::widget::Space::new().width(Length::Fill));
    // The meeting-wide switches, grouped in one glass cluster at the right of
    // the header the way the prototype groups its topbar actions: the network
    // chip, devices, settings, the stats opt-in, and the moderation controls
    // when this participant has them. Every control keeps its own id.
    let mut cluster = row![].spacing(size::S1).align_y(Alignment::Center);
    if live {
        // The network chip (W2-L16): a coloured dot and the quality/reconnect
        // label from the App-level fields the media events maintain.
        let (net_label, net_dot) = net_chip_label(app, lang, tokens);
        cluster = cluster.push(
            container(
                row![
                    text("\u{25CF}").size(11).color(color(net_dot)),
                    text(net_label).size(11),
                ]
                .spacing(size::S1)
                .align_y(Alignment::Center),
            )
            .padding([size::S1, size::S3])
            .id(net_chip_id()),
        );
        // The device control lives in the header (and on the dock pills'
        // carets): the picker is a meeting-wide choice rather than a per-call
        // toggle, and only a live meeting (one with a media handle) can switch
        // a device. The pressed flags are read as plain bools: the style
        // closure must be 'static, so it may not borrow `app`.
        let devices_open = app.devices_open;
        let devices_ink = if devices_open {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        cluster = cluster.push(
            container(glyph_button(
                Icon::Sliders,
                devices_ink,
                15.0,
                i18n::t(lang, K::RoomDevicesButton),
                Some(Message::ToggleDevices),
                tooltip::Position::Bottom,
                move |status| style::segment(tokens, status, devices_open),
            ))
            .id(devices_button_id()),
        );
        let settings_open = app.settings_open;
        let settings_ink = if settings_open {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        cluster = cluster.push(
            container(glyph_button(
                Icon::Settings,
                settings_ink,
                15.0,
                i18n::t(lang, K::SettingsButton),
                Some(Message::ToggleSettings),
                tooltip::Position::Bottom,
                move |status| style::segment(tokens, status, settings_open),
            ))
            .id(settings_button_id()),
        );
    }
    cluster = cluster.push(glyph_button(
        Icon::Eye,
        if show_stats {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        },
        15.0,
        i18n::t(lang, K::StatsToggle),
        Some(Message::ToggleStats),
        tooltip::Position::Bottom,
        move |status| style::segment(tokens, status, show_stats),
    ));
    if let Some(strip) = host_strip(tokens, lang, app, meeting) {
        cluster = cluster.push(strip);
    }
    top = top.push(
        container(cluster)
            .padding([size::S1, size::S2])
            .style(move |_| style::glass_pill(tokens)),
    );

    let mut head = column![top].spacing(size::S2).width(Length::Fill);

    // A refused moderation call is one line under the header, with the server's
    // own reason and a Dismiss: a control that did nothing must not look dead.
    if let Some(sentence) = app.moderation_notice.as_deref() {
        let line = row![
            text(sentence).size(11).color(color(tokens.danger)),
            container(
                button(text(i18n::t(lang, K::CommonDismiss)).size(11))
                    .padding([size::S1, size::S2])
                    .on_press(Message::DismissModeration)
                    .style(move |_, status| style::outlined(tokens, status)),
            )
            .id(moderation_dismiss_id()),
        ]
        .spacing(size::S2)
        .align_y(Alignment::Center);
        head = head.push(container(line).id(moderation_notice_id()));
    }

    // W2-L16: the weak connection's detail line (jitter from the last
    // snapshot) and the terminal reconnect-failure banner with its Retry.
    // The dock's Leave button stays the way out; untouched.
    if live && net_is_weak(app) {
        head = head.push(
            text(i18n::fill(
                i18n::t(lang, K::NetWeakDetail),
                &[("jitter", format!("{:.0}", app.net_jitter_p95_ms))],
            ))
            .size(11)
            .color(color(tokens.text_muted)),
        );
    }
    if live && app.reconnect_failed {
        let line = row![
            text(i18n::t(lang, K::NetDisconnected))
                .size(11)
                .color(color(tokens.danger)),
            container(
                button(text(i18n::t(lang, K::NetRetry)).size(11))
                    .padding([size::S1, size::S2])
                    .on_press(Message::RetryReconnect)
                    .style(move |_, status| style::outlined(tokens, status)),
            )
            .id(net_retry_button_id()),
        ]
        .spacing(size::S2)
        .align_y(Alignment::Center);
        head = head.push(container(line).id(net_failed_banner_id()));
    }

    // The camera's own state, and its loss/retry counters while it is
    // recovering: what makes "it recovered" a fact on the screen rather than a
    // guess from a button that flipped back. One line, always on: a stale "on"
    // or a silently dead toggle is the one thing this screen must never show.
    if let Some(camera) = meeting.camera.as_ref() {
        if camera.is_recovering() {
            // One compact inline row while the supervisor recovers a lost or
            // unavailable camera: the state and its counters, the reason when
            // there is one, and a retry that re-asserts the camera on
            // (`RetryCam`). It is not the dock's toggle: a `Lost`/`Retrying`
            // camera is already on, so the toggle would release the device
            // instead of retrying it.
            // This used to be two stacked lines — a muted badge and a red reason
            // — announcing the same state twice; it is one row, always.
            let state_label = camera_state_key(camera.state)
                .map(|key| i18n::t(lang, key))
                .unwrap_or_default();
            let recovery_line = i18n::fill(
                i18n::t(lang, K::RoomCamRecovery),
                &[
                    ("state", state_label.to_string()),
                    ("lost", camera.counters.lost.to_string()),
                    ("retries", camera.counters.retries.to_string()),
                ],
            );
            let mut line = row![text(recovery_line).size(11).color(color(tokens.text_muted))]
                .spacing(size::S2)
                .align_y(Alignment::Center);
            // The reason is folded into the same row — never a second stacked
            // line. Only its first line is kept: the row is one fixed-height
            // line, so a pasted multi-line value must not split it.
            if let Some(reason) = camera.last_error.as_deref() {
                let reason = reason.split(['\r', '\n']).next().unwrap_or_default();
                line = line.push(
                    text(i18n::fill(
                        i18n::t(lang, K::RoomCamError),
                        &[("reason", reason.to_string())],
                    ))
                    .size(11)
                    .color(color(tokens.danger)),
                );
            }
            line = line.push(
                button(text(i18n::t(lang, K::CommonRetry)).size(11))
                    .padding([size::S1, size::S2])
                    .on_press(Message::RetryCam)
                    .style(move |_, status| style::outlined(tokens, status)),
            );
            head = head.push(line);
        } else if let Some(key) = camera_state_key(camera.state) {
            // Abnormal/transient states (Off/Opening/Lost/Retrying/Paused/
            // Stopped) name themselves in the current language; a healthy
            // Running camera draws no status line at all.
            head = head.push(
                text(i18n::t(lang, key))
                    .size(11)
                    .color(color(tokens.text_muted)),
            );
        }
    }

    // The measurement lines, behind `Stats`. The decode report in particular is
    // the milestone's own number, shown where the load is produced rather than
    // only in a log — but only when asked for.
    if show_stats {
        head = head.push(
            column![
                text(i18n::t(lang, K::RoomStage))
                    .size(11)
                    .color(color(tokens.text_muted)),
                text(i18n::t(
                    lang,
                    if live { K::GridLiveNote } else { K::GridNote }
                ))
                .size(11)
                .color(color(tokens.text_muted)),
                text(stats(meeting))
                    .size(11)
                    .color(color(tokens.text_muted)),
            ]
            .spacing(size::S1),
        );
        if let Some(snapshot) = &meeting.stats {
            head = head.push(
                text(format!("{}", snapshot.report))
                    .size(11)
                    .color(color(tokens.text_muted)),
            );
        }
    }

    let mut room = column![head]
        .spacing(size::S4)
        .width(Length::Fill)
        .height(Length::Fill);
    // The in-breakout HUD and the host's broadcast toast read above the stage,
    // never over the controls: non-blocking by construction.
    if let Some(hud) = breakout_hud(tokens, lang, app) {
        room = room.push(hud);
    }
    if let Some(toast) = breakout_toast(tokens, app) {
        room = room.push(toast);
    }
    // The brushed liquid-metal backdrop sits under the Stage's tiles and
    // controls; it never takes an event.
    room = room.push(
        container(
            Stack::new()
                .width(Length::Fill)
                .height(Length::Fill)
                .push(stage_backdrop(tokens))
                .push(stage(tokens, lang, app, meeting, false, local)),
        )
        .id(stage_area_id())
        .width(Length::Fill)
        .height(Length::Fill),
    );
    // The overflow lane sits between the stage and the dock: reactions from
    // senders with no anchored tile read above the controls, never over them.
    if let Some(lane) = reaction_lane(tokens, app) {
        room = room.push(lane);
    }
    let main: Element<'a, Message> = room
        .push(dock(
            tokens,
            lang,
            meeting,
            app.headphones_ack,
            app.mic_level,
            app.ptt_active,
            app.hand_raised,
            app.reactions_picker_open,
            app.screen_share.as_ref(),
            app.share_audio.as_ref(),
            &app.share_targets,
            &app.share_target,
            app.wb.open,
            crate::whiteboard::open_blocked(app),
            app.pen.armed,
            app.breakout.dock_visible(app),
            app.breakout.manager_open,
            DockMeta {
                people: app.roster.len(),
                chat_unread: app.chat_unread,
                copied: app
                    .copy
                    .as_ref()
                    .is_some_and(|(kind, _)| *kind == CopyKind::Link),
                invite_link: app.share.is_some(),
                panel_open: app.panel.is_some(),
                fullscreen: app.window_fullscreen,
            },
        ))
        .into();

    // The side drawer sits beside the meeting, not over it: the stage reflows to
    // the left of it (the web client's `with-panel` rule), so a room never hides
    // the video behind a panel.
    let body: Element<'a, Message> = match app.panel {
        Some(tab) => row![main, drawer(tokens, lang, app, tab)]
            .spacing(size::S3)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
        None => main,
    };

    // Whether the media thread reported a capture backend this build can use.
    // Read from its own reply (`app.share_audio`) rather than a build-wide
    // global, so the picker's checkbox and the dock's cue are driven by what the
    // thread actually reported and either branch is drivable from a fixture.
    let audio_available = app.share_audio.as_ref().is_some_and(|r| r.available);

    // The whiteboard sheet, when open, sits centred over the stage area (the
    // pickers below still compose over it, so a device/share choice made
    // from the board is never under the sheet).
    let body: Element<'a, Message> = if app.wb.open {
        Stack::new()
            .push(body)
            .push(whiteboard_sheet(tokens, lang, app))
            .into()
    } else {
        body
    };

    // The pen dock floats over the Stage, the share and the whiteboard alike:
    // one layer above the body, under the pickers. (Its ink canvas is mounted
    // inside the Stage itself, where the pointer coordinates are known.)
    // The notice is the next layer up: a floating card at the top right, so a
    // media failure or a removal never takes a row from the meeting under it,
    // and the pen ink cannot sit over its Close.
    // This is the windowed layout (a fullscreen window with no Stage up lands
    // here too): the floating dock is the pen's controls, not the HUD strip.
    let mut body_stack = Stack::new()
        .push(body)
        .push(pen_layer(tokens, lang, app, false));
    if let Some(banner) = &app.notice {
        body_stack = body_stack.push(crate::screens::notice_layer(tokens, lang, banner));
    }
    let body: Element<'a, Message> = body_stack.into();

    // The one top-most overlay layer over the body — the same composition
    // the fullscreen-presenting branch uses over its Stage, so no picker
    // can be occluded by the layout it sits in. The always-open share
    // picker is an overlay while a choice is pending: Share opened it and
    // no share is live or starting. Over the body, not instead of it, so
    // the room stays visible behind the panel.
    let body: Element<'a, Message> = match overlay_layer(tokens, lang, app, audio_available) {
        Some(overlay) => Stack::new().push(body).push(overlay).into(),
        None => body,
    };

    frame(tokens, app, body)
}

/// The running numbers. With a live session the media thread's own snapshot is
/// the source — tiles, mix load and the governor's pressure — and without one the
/// grid's generation cost is, exactly as M1 reported it. Both come from the
/// component that produced them, so the screen cannot report a number nobody
/// measured.
fn stats(meeting: &Meeting) -> String {
    // The render governor only says something when it is acting; a "render 0" on
    // every quiet frame would be noise. When it steps, the level appears beside
    // the decode pressure so a slow grid under render squeeze is visible.
    let render = match meeting.grid.render_pressure() {
        0 => String::new(),
        p => format!(" · render {p}"),
    };
    match &meeting.stats {
        Some(s) => format!(
            "{} · {} tiles · {:.2} cores · pressure {} · mix {}{}",
            meeting.fps,
            meeting.tile_count(),
            s.load_cores,
            s.pressure,
            s.mix.frames_mixed,
            render,
        ),
        None => format!(
            "{} · {} · {:.1} ms{}",
            meeting.fps,
            meeting.grid.generated(),
            meeting.grid.recent_mean_ms(),
            render,
        ),
    }
}

/// Whether the Stage is what the meeting screen shows: a share this client
/// subscribes to, this client's own running share, or either's waiting state.
/// The camera grid is the whole screen only when none of those is true.
///
/// This is `is_presenting` plus the local share: a local share whose preview is
/// not drawable yet (the capture thread has not published a frame, or the
/// window could not be excluded) is still a share on screen - the Stage says
/// why it has no picture - so fullscreen must not fall back to the windowed
/// layout and the Stage must not fall back to the grid.
fn stage_is_up(meeting: &Meeting, local: LocalShare) -> bool {
    meeting.is_presenting() || local.sharing
}

/// The body: the Stage when the room shares a screen this client can see, the
/// camera grid otherwise. A share takes the room's main area — the presenter's
/// picture is what a meeting is looking at — and the cameras move to a strip
/// beneath it rather than disappearing.
fn stage<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    meeting: &'a Meeting,
    fullscreen: bool,
    local: LocalShare,
) -> Element<'a, Message> {
    // A remote share's decoded frame, or this client's own preview when it is
    // the presenter: the room's slot cannot name the local sharer, so a local
    // share falls back to the capture thread's frame. A local share whose window
    // could not be excluded from capture draws no preview at all: the captured
    // display would contain the Stage and mirror it inside itself without end.
    let picture = if local.sharing && !local.excluded {
        None
    } else {
        meeting.stage_tile().or_else(|| meeting.local_stage())
    };
    // A running local share is on the Stage even before its preview exists
    // (the waiting card says why), exactly as a remote presenter's slot is:
    // the camera grid is only for a room that shares nothing.
    let presenting = stage_is_up(meeting, local);
    match stage_screen(presenting, picture.is_some()) {
        StageScreen::Grid => grid_stage(tokens, app, meeting),
        StageScreen::Waiting => share_stage(tokens, lang, app, meeting, None, fullscreen, local),
        StageScreen::Presenting => {
            share_stage(tokens, lang, app, meeting, picture, fullscreen, local)
        }
    }
}

/// The fit the Stage picture is drawn with in a fullscreen window: the room's
/// own mode, and never `Cover`.
///
/// Fullscreen is the whole window, and the window is almost never the shared
/// picture's aspect, so something has to give on the short axis. `Contain`
/// letterboxes - black bars - and keeps 100% of the shared content at its exact
/// aspect; `Cover` crops the overflow, which is the one thing a shared screen
/// must never do: a taskbar, a sidebar, the top line of a document simply
/// leave the screen. A previous pass forced `Cover` here and lost exactly that
/// content. `Contain` and the explicit 1:1 zoom (which pans) pass through; a
/// stored crop is not a mode the fullscreen Stage honours. The model's fit is
/// untouched either way, so the bar's buttons keep naming what the Stage is
/// doing, and [`crate::app::annotation_mounted`] - which requires `Contain` -
/// can stay live in fullscreen.
fn fullscreen_fit(room_fit: Fit) -> Fit {
    match room_fit {
        Fit::Cover => Fit::Contain,
        other => other,
    }
}

/// The aspect the ink layer maps through: the picture's own, so a normalised
/// point names the same pixel of the shared picture whatever the Stage's
/// letterbox does. Falls back to the box's aspect when the source size is not
/// known yet.
fn ink_aspect(source: Option<(u32, u32)>, width: f32, height: f32) -> f32 {
    source
        .map(|(w, h)| w as f32 / h.max(1) as f32)
        .unwrap_or(width.max(1.0) / height.max(1.0))
}

/// The shared screen and the camera strip under it.
///
/// Laid out through `Responsive` because the pan controls are the one thing here
/// that depends on the space the Stage actually got: the picture's box is the
/// Stage minus the camera strip (outside fullscreen), a fixed height, so "is the
/// 1:1 picture bigger than the Stage" is a real measurement rather than a guess
/// about the window. The Stage bar floats over the picture and costs it nothing.
fn share_stage<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    meeting: &'a Meeting,
    picture: Option<Tile>,
    fullscreen: bool,
    local: LocalShare,
) -> Element<'a, Message> {
    let source = picture.as_ref().map(|tile| tile.source());
    // The room's fit as the model holds it. Fullscreen never changes it: the
    // picture keeps the room's mode so a fullscreen window letterboxes rather
    // than crops (see `fullscreen_fit`), and the ink layer maps through the
    // same rectangle the picture is drawn in.
    let room_fit = meeting.live.as_ref().map_or(STAGE_FIT, |live| live.fit);
    // The names the strip should mark as speaking. Computed before the closure
    // and moved in, so the set is owned by the widget rather than by a view local
    // that would drop before the element is drawn.
    let speaking = speaking_names(app, meeting);
    let reaction_badges = reaction_badges_by_participant(app);
    iced::widget::Responsive::new(move |avail| {
        // The camera strip is the only thing under the picture (the Stage bar
        // floats over it in both modes), so the picture's box follows exactly:
        // the whole Stage minus the strip and its gap.
        let below = if fullscreen { 0.0 } else { THUMB_H + size::S2 };
        let stage_h = (avail.height - below).max(1.0);
        let overflows = source.is_some_and(|(width, height)| {
            tile::one_to_one_overflows(width, height, avail.width.max(1.0), stage_h, PAN_SCALE)
        });

        let screen: Element<'a, Message> = match picture.clone() {
            Some(picture) => {
                // The room's fit, in every window mode: fullscreen includes it
                // rather than cropping to the window's aspect.
                let fit = if fullscreen {
                    fullscreen_fit(room_fit)
                } else {
                    room_fit
                };
                let picture = if fit == room_fit {
                    picture
                } else {
                    picture.with_fit(fit, [0.0, 0.0])
                };
                tile_cell(tokens, picture, fullscreen)
            }
            None => container(
                column![
                    text(i18n::t(lang, K::StageTitle)).size(16),
                    text(i18n::t(lang, stage_card(local)))
                        .size(12)
                        .color(color(tokens.text_muted)),
                ]
                .spacing(size::S2)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(move |_| style::stage_clear(tokens))
            .into(),
        };
        // The annotation layer, exactly over the picture, when it is live and
        // the Stage shows the whole picture (`Contain`): only then do the
        // layer's normalised coordinates and the picture's rectangle agree.
        // The presenter draws on the Win32 overlay, so the program ignores
        // pointer input there but still mirrors the scene.
        // The always-on pen's local ink layer, exactly over the picture. It
        // only exists while the pen is armed, so an ordinary click on the
        // Stage stays a click; arming the pen is the explicit choice to draw.
        // In 1:1 (and panned) the picture is drawn at native scale and offset,
        // so a normalised point no longer names the pixel under the cursor:
        // the ink layer waits for the whole-picture fit, exactly as the
        // annotation layer does.
        let whole_picture = meeting
            .live
            .as_ref()
            .is_none_or(|live| live.fit == crate::tile::Fit::Contain);
        // The aspect the ink layer maps through: the picture's own while it is
        // letterboxed, so the ink rectangle and the picture rectangle are the
        // same rect.
        let aspect = ink_aspect(source, avail.width, stage_h);
        let screen: Element<'a, Message> = if pen_mounted(app) && whole_picture {
            // Ink on a shared screen is normalised to the video content rect,
            // so Fit / 1:1 / a resize keep every stroke on the same pixel of
            // the shared picture.
            Stack::new()
                .width(Length::Fill)
                .height(Length::Fill)
                .push(screen)
                .push(
                    canvas::Canvas::new(
                        PenProgram::from_state(&app.pen, tokens, crate::app::reaction_now_ms())
                            .with_content_aspect(Some(aspect)),
                    )
                    .width(Length::Fill)
                    .height(Length::Fill),
                )
                .into()
        } else {
            screen
        };
        // The shared annotation layer sits above the local pen, matching the
        // web client: when it can take input, it is the one that gets the click.
        let screen: Element<'a, Message> = if crate::app::annotation_mounted(app) {
            Stack::new()
                .width(Length::Fill)
                .height(Length::Fill)
                .push(screen)
                .push(
                    canvas::Canvas::new(AnnotationProgram::from_app(app))
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .into()
        } else {
            screen
        };
        // The pen's text field stays above both: it is a focused input, not ink.
        let screen: Element<'a, Message> =
            match pen_text_field(tokens, lang, app, avail.width, stage_h, Some(aspect)) {
                Some(field) => Stack::new()
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .push(screen)
                    .push(field)
                    .into(),
                None => screen,
            };

        // The Stage bar floats over the picture instead of taking a row, in
        // both modes: a row above the picture is a band the picture never gets
        // back, and the picture is the meeting. It stays at the foot of the
        // Stage, a translucent pill over the picture's bottom edge; fullscreen
        // keeps it as the only chrome left, windowed keeps it clear of the
        // camera strip below.
        let bar = stage_bar(
            tokens,
            lang,
            meeting,
            fullscreen,
            overflows,
            local.sharing,
            app.pen.armed,
        );
        // The HUD hides itself after STAGE_HUD_IDLE without a pointer move;
        // the picture underneath never depends on it. In fullscreen armed with
        // the pen, the compact pen strip rides inside this same HUD layer (the
        // floating dock is not drawn there), so every tool/colour/width and
        // undo/redo/clear works without leaving fullscreen.
        let bar_hidden = fullscreen && app.stage_hud.idle;
        let mut stage_picture = Stack::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(screen);
        if !bar_hidden {
            let mut hud = column![].spacing(size::S2).align_x(Alignment::Center);
            if fullscreen && app.pen.armed && !app.wb.open {
                hud = hud.push(fullscreen_pen_strip(tokens, lang, app));
            }
            hud = hud.push(
                container(bar)
                    .max_width(960.0)
                    .padding([size::S1, size::S2])
                    .style(move |_| style::glass_pill(tokens)),
            );
            // Hovering the HUD/strip holds the auto-hide awake; leaving it
            // restarts the full idle window.
            let hud = MouseArea::new(hud)
                .on_enter(Message::Stage(StageMsg::HudHover(true)))
                .on_exit(Message::Stage(StageMsg::HudHover(false)));
            stage_picture = stage_picture.push(
                container(hud)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(if fullscreen { size::S3 } else { size::S2 })
                    .align_x(iced::alignment::Horizontal::Center)
                    .align_y(iced::alignment::Vertical::Bottom),
            );
        }
        let mut body = column![]
            .spacing(size::S2)
            .width(Length::Fill)
            .height(Length::Fill)
            .push(stage_picture);

        // The cameras keep their place, so a share never hides the people: the
        // same decoded pictures at a fixed 16:9 thumbnail, the render governor's
        // decision applying to the remote ones exactly as it did in the grid
        // (the local self-view is one canvas and is not governed). The row
        // scrolls sideways when the room outgrows the window; a single camera
        // used to fill the whole width as a 1200 px band. Fullscreen drops the
        // strip: it is chrome, and the Stage is the meeting there.
        if !fullscreen {
            let mut strip = row![]
                .spacing(size::S2)
                .align_y(Alignment::Center)
                .height(Length::Fixed(THUMB_H));
            for named in meeting.camera_tiles().into_iter().take(MAX_THUMBS) {
                let is_speaking = speaking.contains(named.name.trim());
                let reactions = reaction_badges
                    .get(&named.participant_id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                strip = strip.push(
                    container(labelled_tile(tokens, named, reactions))
                        .width(Length::Fixed(THUMB_W))
                        .height(Length::Fixed(THUMB_H))
                        .padding(CARD_INSET)
                        .style(move |_| {
                            if is_speaking {
                                style::speaking_card(tokens)
                            } else {
                                style::gallery_card(tokens)
                            }
                        }),
                );
            }
            body = body.push(
                scrollable(strip)
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new(),
                    ))
                    .width(Length::Fill)
                    .height(Length::Fixed(THUMB_H)),
            );
        }

        // In fullscreen any pointer move over the Stage pokes the HUD back
        // into view; the bar is the only chrome left there.
        if fullscreen {
            MouseArea::new(body)
                .on_move(|_| Message::Stage(StageMsg::HudPoke))
                .into()
        } else {
            body.into()
        }
    })
    .into()
}

/// The Stage bar's "who is sharing" sentence.
///
/// A remote presenter is named by the roster's display name, cut to one line,
/// and falls back to the participant id only when the roster has no entry for
/// them (a participant who joined after this client). The id is always true, so
/// an unknown presenter still reads as someone rather than as an empty sentence.
/// The local sharer is the exception: its own id is never in the roster (a
/// client is not one of its own subscribers), so naming it by id would print the
/// raw 32-hex participant id. It says so in words instead. Pure so the rule is a
/// value a test can pin.
fn stage_bar_title(lang: Lang, who: Option<String>, me_sharing: bool) -> String {
    if me_sharing {
        return i18n::t(lang, K::RoomShareSharing).to_string();
    }
    match who {
        Some(name) => i18n::fill(i18n::t(lang, K::StageSharing), &[("name", one_line(&name))]),
        None => i18n::t(lang, K::StageTitle).to_string(),
    }
}

/// The Stage's own bar: who is sharing, one button per fit (the pressed one is
/// the mode in force), a fullscreen toggle, and - in 1:1 - the pan controls. The
/// room's share policy appears here when only the host may share, so a guest
/// reads why the room would refuse a claim.
fn stage_bar<'a>(
    tokens: Tokens,
    lang: Lang,
    meeting: &'a Meeting,
    fullscreen: bool,
    picture_pans: bool,
    me_sharing: bool,
    pen_armed: bool,
) -> Element<'a, Message> {
    let mut bar = row![]
        .spacing(size::S2)
        .align_y(Alignment::Center)
        // The bar is always the floating pill now (windowed and fullscreen),
        // so it hugs its controls instead of stretching a translucent band
        // across the picture; the title takes no slack it would only paint.
        .width(Length::Shrink)
        // Fixed so the pill is one predictable height over the picture.
        .height(Length::Fixed(BAR_H));

    // Who is sharing, in the bar's own words.
    let who = meeting
        .live
        .as_ref()
        .and_then(|live| presenter_label(live.share.presenter.as_deref(), &live.layout));
    let title = text(stage_bar_title(lang, who, me_sharing)).size(12);
    bar = bar.push(container(title.color(color(tokens.text_muted))).width(Length::Shrink));

    if let Some(live) = meeting.live.as_ref() {
        // One button per shape: the whole picture, one source pixel per device
        // pixel, and the window's own fullscreen. The pressed style marks the
        // mode in force, so the bar never lies about what the Stage is doing —
        // the old single control named the mode it would switch *to*, which read
        // as "Fit" while the picture was still cropped.
        for (fit, icon, key) in [
            (Fit::Contain, Icon::Fit, K::StageFitContain),
            (Fit::Native1to1, Icon::Scale11, K::StageFitNative),
        ] {
            let active = live.fit == fit;
            let ink = if active {
                color(tokens.on_indigo)
            } else {
                color(tokens.text)
            };
            bar = bar.push(glyph_button(
                icon,
                ink,
                14.0,
                i18n::t(lang, key),
                Some(Message::Stage(StageMsg::SetFit(fit))),
                tooltip::Position::Bottom,
                move |status| style::segment(tokens, status, active),
            ));
        }
        let fullscreen_ink = if fullscreen {
            color(tokens.on_indigo)
        } else {
            color(tokens.text)
        };
        bar = bar.push(glyph_button(
            Icon::Fullscreen,
            fullscreen_ink,
            14.0,
            i18n::t(lang, fullscreen_label(fullscreen)),
            Some(Message::Stage(StageMsg::SetFullscreen(!fullscreen))),
            tooltip::Position::Bottom,
            move |status| style::segment(tokens, status, fullscreen),
        ));
        // Fullscreen drops the dock, so the HUD carries the Pen toggle: the
        // only visible way to arm the pen while the Stage fills the window.
        if fullscreen {
            let pen_ink = if pen_armed {
                color(tokens.on_indigo)
            } else {
                color(tokens.text)
            };
            bar = bar.push(
                container(glyph_button(
                    Icon::Pen,
                    pen_ink,
                    14.0,
                    i18n::t(lang, K::WbPen),
                    Some(Message::Pen(PenMsg::Tool(PenTool::Pen))),
                    tooltip::Position::Bottom,
                    move |status| style::segment(tokens, status, pen_armed),
                ))
                .id(stage_hud_pen_id()),
            );
        }
        if pan_controls(live.fit, picture_pans) {
            // One chevron, turned into the four directions: up is the glyph's
            // own orientation, so left/right/down are -90°, +90° and 180°.
            for (label, turn, msg) in [
                (
                    K::StagePanLeft,
                    -std::f32::consts::FRAC_PI_2,
                    StageMsg::Pan(-PAN_STEP, 0.0),
                ),
                (
                    K::StagePanRight,
                    std::f32::consts::FRAC_PI_2,
                    StageMsg::Pan(PAN_STEP, 0.0),
                ),
                (K::StagePanUp, 0.0, StageMsg::Pan(0.0, -PAN_STEP)),
                (
                    K::StagePanDown,
                    std::f32::consts::PI,
                    StageMsg::Pan(0.0, PAN_STEP),
                ),
            ] {
                bar = bar.push(tip(
                    button(control_icon(Icon::Chevron, color(tokens.text), 14.0, turn))
                        .padding(size::S1)
                        .on_press(Message::Stage(msg))
                        .style(move |_, status| style::dock_button(tokens, status, true)),
                    i18n::t(lang, label),
                    tooltip::Position::Bottom,
                ));
            }
            bar = bar.push(glyph_button(
                Icon::Refresh,
                color(tokens.text),
                14.0,
                i18n::t(lang, K::StageResetPan),
                Some(Message::Stage(StageMsg::ResetPan)),
                tooltip::Position::Bottom,
                move |status| style::dock_button(tokens, status, true),
            ));
        }
        if live.share.policy == "host_only" {
            bar = bar.push(
                text(i18n::t(lang, K::StagePolicyHostOnly))
                    .size(11)
                    .color(color(tokens.text_muted)),
            );
        }
    }

    bar.into()
}

/// The camera grid: one column per card up to a full row (`gallery_columns`),
/// then the fixed `COLUMNS`-wide budget table, with as many rows as the cell
/// count needs. This is the whole screen when nobody is sharing. A cell is the
/// participant's picture when it has decoded one and their name card until it
/// has, so a room whose share just ended still shows its people.
///
/// Cells are laid out at [`grid_cell`]: a 16:9 box sized from the space the grid
/// actually has, centred in the stage. Letting the row fill the stage's height
/// instead made a one-camera room a ~194x775 vertical band (iter-6
/// `06-stopped-grid.png`) because the cell took 1/5 of the width and all of the
/// height, and the shader then cropped the picture to that column.
fn grid_stage<'a>(tokens: Tokens, app: &'a App, meeting: &'a Meeting) -> Element<'a, Message> {
    let tiles = meeting.tiles();
    // The pager under the canvas, only when the room takes more than one
    // page: at one page the grid below is exactly the element it was before
    // paging existed, byte for byte. The page shown is the clamped one, so
    // the label can never name a page the room no longer has.
    let pager_dims: Option<(usize, usize)> = meeting.live.as_ref().and_then(|live| {
        let total = live.layout.publishers.len();
        let pages = crate::screens::gallery_total_pages(total, live.gallery_page_size);
        (pages > 1).then(|| {
            (
                crate::screens::gallery_clamped_page(
                    live.gallery_page,
                    live.gallery_page_size,
                    total,
                ),
                pages,
            )
        })
    });
    let lang = app.lang;
    // The grid's own fullscreen toggle mirrors the Stage bar's: same label,
    // same message, same live-session guard (the synthetic budget grid has
    // no live session to put fullscreen, exactly as on_stage refuses it).
    let fullscreen = app.window_fullscreen;
    let has_live = meeting.live.is_some();
    // The names to ring as the active speaker, computed once and moved into the
    // layout closure: a roster the media thread just published, plus this
    // client's own optimistic flag from the meter.
    let speaking = speaking_names(app, meeting);
    let reaction_badges = reaction_badges_by_participant(app);
    iced::widget::Responsive::new(move |avail| {
        // One column per card up to a full row: two people are two equal cards
        // side by side, not two tiles at the left of a five-wide row. Past a row
        // the grid is the fixed five-wide budget table, so 25 tiles stay 5×5.
        let cols = gallery_columns(tiles.len());
        let rows_n = tiles.len().div_ceil(cols).max(1);
        // The fullscreen row under the canvas takes its height off the
        // space the cells are sized from, so a cell never overflows the
        // canvas it is drawn in.
        let bottom_h = if has_live { BAR_H + size::S2 } else { 0.0 };
        let cell_avail = iced::Size::new(avail.width, (avail.height - bottom_h).max(1.0));
        let cell = grid_cell(cell_avail, cols, rows_n);
        let mut rows = column![].spacing(GRID_GUTTER);

        let mut slot = 0;
        for chunk in tiles.chunks(cols) {
            let mut line = row![].spacing(GRID_GUTTER);
            for tile in chunk {
                let is_speaking = speaking.contains(gallery_tile_name(tile));
                // Only a decoded Picture tile anchors badges; a placeholder
                // card has no picture corner to draw on, so its sender's
                // reactions ride the overflow lane instead.
                let participant = match tile {
                    GalleryTile::Picture(named) => named.participant_id.clone(),
                    GalleryTile::Placeholder(card) => card.participant_id.clone(),
                };
                let anchored = matches!(tile, GalleryTile::Picture(_));
                let reactions: &[(ReactionKind, f32)] = if anchored {
                    reaction_badges
                        .get(&participant)
                        .map(Vec::as_slice)
                        .unwrap_or(&[])
                } else {
                    &[]
                };
                line = line.push(grid_cell_widget(
                    tokens,
                    tile.clone(),
                    cell,
                    slot,
                    is_speaking,
                    reactions,
                ));
                slot += 1;
            }
            // A short last row is padded with empty space of the same width so
            // the tiles above keep their size.
            for _ in chunk.len()..cols {
                line = line.push(iced::widget::Space::new().width(Length::Fixed(cell.width)));
            }
            rows = rows.push(line);
        }

        let canvas: Element<'a, Message> = container(rows)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(GRID_PAD)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .id(gallery_canvas_id())
            .style(move |_| style::stage_clear(tokens))
            .into();
        // The always-on pen draws over the gallery too, mounted only while
        // armed (see share_stage).
        let canvas: Element<'a, Message> = if pen_mounted(app) {
            let surface_h = (avail.height - bottom_h).max(1.0);
            let mut stack = Stack::new()
                .width(Length::Fill)
                .height(Length::Fill)
                .push(canvas)
                .push(
                    canvas::Canvas::new(PenProgram::from_state(
                        &app.pen,
                        tokens,
                        crate::app::reaction_now_ms(),
                    ))
                    .width(Length::Fill)
                    .height(Length::Fill),
                );
            if let Some(field) = pen_text_field(tokens, lang, app, avail.width, surface_h, None) {
                stack = stack.push(field);
            }
            stack.into()
        } else {
            canvas
        };

        let mut body = column![canvas]
            .spacing(size::S2)
            .width(Length::Fill)
            .height(Length::Fill);
        if let Some((page, pages)) = pager_dims {
            body = body.push(gallery_pager(tokens, lang, page, pages));
        }
        if has_live {
            let fullscreen_ink = if fullscreen {
                color(tokens.on_indigo)
            } else {
                color(tokens.text)
            };
            body = body.push(
                container(glyph_button(
                    Icon::Fullscreen,
                    fullscreen_ink,
                    14.0,
                    i18n::t(lang, fullscreen_label(fullscreen)),
                    Some(Message::Stage(StageMsg::SetFullscreen(!fullscreen))),
                    tooltip::Position::Top,
                    move |status| style::segment(tokens, status, fullscreen),
                ))
                .width(Length::Fill)
                .align_x(iced::alignment::Horizontal::Right),
            );
        }
        body.into()
    })
    .into()
}

/// The participant name a gallery cell carries, trimmed, so it can be matched
/// against [`speaking_names`]. Empty for the synthetic budget grid, which has no
/// participant to name.
fn gallery_tile_name(tile: &crate::tile::GalleryTile) -> &str {
    match tile {
        crate::tile::GalleryTile::Picture(named) => named.name.trim(),
        crate::tile::GalleryTile::Placeholder(card) => card.name.trim(),
    }
}

/// The names the gallery and the camera strip should ring as the active speaker.
///
/// Every roster participant the server reports as speaking with an open mic is
/// included, plus this client's own joined display name while its meter reads at
/// or above [`crate::media::SPEAKING_ONSET`] — the same optimistic rule the media
/// thread uses to report speaking, so the local tile lights up the instant the
/// person talks rather than a round trip later. Matching by name (not
/// participant id) is what the tiles carry: `participant_label` labels a card
/// with the roster's display name, and the self-view is labelled with the joined
/// name, so a name is the only key a drawn tile has.
fn speaking_names(app: &App, meeting: &Meeting) -> std::collections::HashSet<String> {
    let mut names: std::collections::HashSet<String> = app
        .roster
        .iter()
        .filter(|entry| entry.speaking && !entry.mic_muted)
        .map(|entry| entry.name.trim().to_string())
        .collect();
    if app.mic_level >= crate::media::SPEAKING_ONSET {
        names.insert(meeting.name.trim().to_string());
    }
    names
}

/// The `widget::Id` of the gallery canvas. A test finds this to measure the box
/// the cards are laid out in, so a card's margin is compared against the canvas
/// rather than guessed from the window.
pub(crate) fn gallery_canvas_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-gallery-canvas")
}

/// The `widget::Id` of the gallery card at `slot`. Stable so a test can read the
/// real laid-out rectangle of a participant's cell — its place in the grid, its
/// gutters and its margins — instead of inferring the cell from where a name's
/// text happened to land.
pub(crate) fn gallery_cell_id(slot: usize) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-gallery-cell-{slot}"))
}

/// The `widget::Id` of the gallery pager's Previous control, so a UI test can
/// find the button that turns the page back.
pub(crate) fn gallery_prev_id() -> iced::widget::Id {
    iced::widget::Id::from("gallery_prev")
}

/// The `widget::Id` of the gallery pager's Next control, so a UI test can find
/// the button that turns the page forward.
pub(crate) fn gallery_next_id() -> iced::widget::Id {
    iced::widget::Id::from("gallery_next")
}

/// The gallery pager bar: Previous, the page counter, Next, centred under the
/// canvas. Drawn only when the room takes more than one page (see
/// [`grid_stage`]); both buttons dispatch `Message::GalleryPageDelta`, and the
/// clamp at the ends lives in [`on_gallery_page`], so a press past the last
/// page changes nothing rather than needing a disabled state to say so.
fn gallery_pager<'a>(
    tokens: Tokens,
    lang: Lang,
    page: usize,
    pages: usize,
) -> Element<'a, Message> {
    let label = i18n::fill(
        i18n::t(lang, K::GalleryPageOf),
        &[
            ("page", (page + 1).to_string()),
            ("total", pages.to_string()),
        ],
    );
    let prev = button(text(i18n::t(lang, K::GalleryPrev)).size(12))
        .padding([size::S1, size::S3])
        .on_press(Message::GalleryPageDelta(-1))
        .style(move |_, status| style::dock_button(tokens, status, true));
    let next = button(text(i18n::t(lang, K::GalleryNext)).size(12))
        .padding([size::S1, size::S3])
        .on_press(Message::GalleryPageDelta(1))
        .style(move |_, status| style::dock_button(tokens, status, true));
    container(
        row![
            container(prev).id(gallery_prev_id()),
            text(label).size(12),
            container(next).id(gallery_next_id()),
        ]
        .spacing(size::S2)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .center_x(Length::Fill)
    .into()
}

/// The columns a gallery of `count` cards is laid out in.
///
/// Up to one row's worth, one column per card: that is what makes a small room
/// read as a grid of equal cells rather than a couple of tiles in a wide empty
/// row. Past [`COLUMNS`] the layout is the fixed five-wide table the budget
/// milestone measures.
fn gallery_columns(count: usize) -> usize {
    count.clamp(1, COLUMNS)
}

/// The box one grid tile gets inside `avail`, for a `cols`-wide grid `rows` tall.
///
/// 16:9 is the shape a camera is captured in. The width comes from the card
/// count; the height follows from it and is only reduced (with the width, so the
/// ratio holds) when the rows cannot all fit. The width is capped at
/// [`MAX_CELL_W`] so a two-person room gets two normal cards centred in the
/// canvas rather than two half-window pictures.
fn grid_cell(avail: iced::Size, cols: usize, rows: usize) -> iced::Size {
    const AR: f32 = 9.0 / 16.0;
    let cols = cols.max(1);
    let rows = rows.max(1);
    let inner_w = (avail.width - 2.0 * GRID_PAD - (cols as f32 - 1.0) * GRID_GUTTER).max(1.0);
    let inner_h = (avail.height - 2.0 * GRID_PAD - (rows as f32 - 1.0) * GRID_GUTTER).max(1.0);

    let mut w = (inner_w / cols as f32).min(MAX_CELL_W);
    let mut h = w * AR;
    let max_h = inner_h / rows as f32;
    if h > max_h {
        h = max_h;
        w = h / AR;
    }
    iced::Size::new(w.max(1.0), h.max(1.0))
}

/// One grid cell at an explicit size: a decoded picture inset inside a framed
/// card and labelled bottom-left, or the camera-less card for a publisher
/// with no picture yet. The frame is drawn around the picture, not under it, so a
/// room reads as a grid of cards rather than one black slab with floating names.
fn grid_cell_widget<'a>(
    tokens: Tokens,
    tile: GalleryTile,
    cell: iced::Size,
    slot: usize,
    speaking: bool,
    reactions: &[(ReactionKind, f32)],
) -> Element<'a, Message> {
    let (content, absent): (Element<'a, Message>, bool) = match tile {
        GalleryTile::Picture(named) => (labelled_tile(tokens, named, reactions), false),
        GalleryTile::Placeholder(card) => (placeholder_card(tokens, &card), true),
    };
    container(content)
        .width(Length::Fixed(cell.width))
        .height(Length::Fixed(cell.height))
        // The picture sits inside the frame. A container paints its border before
        // its child, so a full-bleed shader would cover the frame; the inset is
        // what makes the card's edge and its rounded corners actually show.
        .padding(CARD_INSET)
        // The cell's own id, so a test can measure this card's rectangle.
        .id(gallery_cell_id(slot))
        .style(move |_| {
            if absent {
                style::tile_absent(tokens)
            } else if speaking {
                // The active speaker's frame is swapped for a bright ring. The
                // border width changes, not the box, so a room does not reflow
                // when someone starts talking.
                style::speaking_card(tokens)
            } else {
                style::gallery_card(tokens)
            }
        })
        .into()
}

/// The reaction badges for a participant: their live reactions, each with its
/// own phase (age over the overlay's TTL) for the rise-and-fade. Grouped once
/// per view so every tile reads the same snapshot, pruned by the app's clock.
fn reaction_badges_by_participant(app: &App) -> HashMap<String, Vec<(ReactionKind, f32)>> {
    let now = crate::app::reaction_now_ms();
    let ttl = ReactionOverlayState::TTL_MS as f32;
    let mut by: HashMap<String, Vec<(ReactionKind, f32)>> = HashMap::new();
    for reaction in app.reaction_overlay.active() {
        let age = now.saturating_sub(reaction.born_ms) as f32;
        by.entry(reaction.participant_id.clone())
            .or_default()
            .push((reaction.kind, (age / ttl).clamp(0.0, 1.0)));
    }
    by
}

/// The badge column drawn over a tile's bottom-right corner: at most
/// [`REACTION_BADGES_PER_TILE`] gestures, newest last, each rising and fading
/// with its own phase.
const REACTION_BADGES_PER_TILE: usize = 3;

fn reaction_badge_layer<'a>(
    tokens: Tokens,
    badges: &[(ReactionKind, f32)],
) -> Option<Element<'a, Message>> {
    if badges.is_empty() {
        return None;
    }
    let shown = &badges[badges.len().saturating_sub(REACTION_BADGES_PER_TILE)..];
    let mut stack = column![].spacing(size::S1).align_x(Alignment::End);
    for &(kind, phase) in shown {
        // The badge rises as it fades: phase 0 sits on the corner, phase 1 has
        // climbed past the tile edge (clipped by the stack) at low alpha.
        let rise = phase * 26.0;
        stack = stack.push(
            container(reaction_icon(kind, 16.0, 1.0 - phase))
                .padding(iced::Padding {
                    top: size::S1,
                    right: size::S1,
                    bottom: rise,
                    left: size::S1,
                })
                .style(move |_| style::badge(tokens)),
        );
    }
    Some(
        container(stack)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(size::S2)
            .align_x(iced::alignment::Horizontal::Right)
            .align_y(iced::alignment::Vertical::Bottom)
            .into(),
    )
}

/// A decoded picture with its participant's name pinned bottom-left. The label is
/// drawn over the video, so a tile identifies its participant even when the frame
/// is solid black. An empty name (the synthetic budget grid) draws no label: there
/// is no participant to name, and inventing one would be a lie on the screen.
///
/// The stack clips: a display name long enough to outrun a thumbnail is cut at the
/// tile's edge instead of spilling over the neighbouring cell.
fn labelled_tile<'a>(
    tokens: Tokens,
    named: tile::NamedTile,
    reactions: &[(ReactionKind, f32)],
) -> Element<'a, Message> {
    let mut stack = Stack::new()
        .width(Length::Fill)
        .height(Length::Fill)
        .clip(true)
        .push(shader(named.tile).width(Length::Fill).height(Length::Fill));
    if let Some(badges) = reaction_badge_layer(tokens, reactions) {
        stack = stack.push(badges);
    }
    if !named.name.is_empty() {
        stack = stack.push(
            container(name_pill(tokens, &named.name))
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(size::S2)
                .align_x(iced::alignment::Horizontal::Left)
                .align_y(iced::alignment::Vertical::Bottom),
        );
    }
    stack.into()
}

/// The participant's name in a pill sized for one line over a video tile. The
/// pill's own fill and ink are mode-aware (frosted white over the light silver,
/// the translucent dark pill at night), so the name stays legible on a bright
/// frame as well as a black one; the container passes its ink down, so the text
/// carries no colour of its own.
fn name_pill<'a>(tokens: Tokens, name: &str) -> Element<'a, Message> {
    container(text(one_line(name)).size(11))
        .padding([size::S1, size::S2])
        .style(move |_| style::name_pill(tokens))
        .into()
}

/// One reaction gesture drawn as filled vector art.
///
/// The workspace's iced has no `svg` feature, so an icon here is a small
/// `canvas` program: bezier/ellipse paths in a 24-unit design box, scaled into
/// the widget's bounds. Shapes are filled (not emoji text, not inline SVG), so
/// they render identically on every platform with no font or asset.
struct ReactionIcon {
    kind: ReactionKind,
    /// The design box's side in logical pixels; the widget is sized to it.
    size: f32,
    /// Overall opacity, `0.0..=1.0`: a badge fades with its age.
    alpha: f32,
}

impl ReactionIcon {
    fn new(kind: ReactionKind, size: f32) -> Self {
        Self {
            kind,
            size,
            alpha: 1.0,
        }
    }

    fn with_alpha(mut self, alpha: f32) -> Self {
        self.alpha = alpha.clamp(0.0, 1.0);
        self
    }
}

/// The gesture's colour, at `alpha`: the product's reaction palette (amber
/// thumbs, sky clap, red heart, yellow laugh).
fn reaction_color(kind: ReactionKind, alpha: f32) -> iced::Color {
    let (r, g, b) = match kind {
        ReactionKind::ThumbsUp => (1.0, 0.690, 0.125),
        ReactionKind::Clap => (0.220, 0.741, 0.973),
        ReactionKind::Heart => (0.957, 0.247, 0.369),
        ReactionKind::Laugh => (0.980, 0.800, 0.082),
    };
    iced::Color::from_rgba(r, g, b, alpha.clamp(0.0, 1.0))
}

/// The dark ink the laugh's eyes and mouth use over its yellow face.
fn reaction_ink(alpha: f32) -> iced::Color {
    iced::Color::from_rgba(0.122, 0.161, 0.216, alpha.clamp(0.0, 1.0))
}

impl<Message> canvas::Program<Message> for ReactionIcon {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let side = self.size.min(bounds.width).min(bounds.height).max(1.0);
        let k = side / 24.0;
        let ox = (bounds.width - side) / 2.0;
        let oy = (bounds.height - side) / 2.0;
        // The design box is 24 × 24; `pt` maps it into this widget's bounds.
        let pt = move |x: f32, y: f32| iced::Point::new(ox + x * k, oy + y * k);
        let alpha = self.alpha;
        let pi = std::f32::consts::PI;

        match self.kind {
            ReactionKind::Heart => {
                let heart = canvas::Path::new(|p| {
                    p.move_to(pt(12.0, 20.8));
                    p.bezier_curve_to(pt(5.9, 15.8), pt(3.4, 12.5), pt(3.4, 9.3));
                    p.bezier_curve_to(pt(3.4, 6.2), pt(5.8, 3.9), pt(8.8, 3.9));
                    p.bezier_curve_to(pt(10.3, 3.9), pt(11.4, 4.6), pt(12.0, 5.6));
                    p.bezier_curve_to(pt(12.6, 4.6), pt(13.7, 3.9), pt(15.2, 3.9));
                    p.bezier_curve_to(pt(18.2, 3.9), pt(20.6, 6.2), pt(20.6, 9.3));
                    p.bezier_curve_to(pt(20.6, 12.5), pt(18.1, 15.8), pt(12.0, 20.8));
                    p.close();
                });
                frame.fill(&heart, reaction_color(ReactionKind::Heart, alpha));
            }
            ReactionKind::Laugh => {
                let face = canvas::Path::circle(pt(12.0, 12.0), 8.6 * k);
                frame.fill(&face, reaction_color(ReactionKind::Laugh, alpha));
                let ink = reaction_ink(alpha);
                for cx in [9.0, 15.0] {
                    let eye = canvas::Path::circle(pt(cx, 9.6), 1.15 * k);
                    frame.fill(&eye, ink);
                }
                let mouth = canvas::Path::new(|p| {
                    p.ellipse(canvas::path::arc::Elliptical {
                        center: pt(12.0, 12.6),
                        radii: iced::Vector::new(4.6 * k, 4.2 * k),
                        rotation: iced::Radians(0.0),
                        start_angle: iced::Radians(0.15 * pi),
                        end_angle: iced::Radians(0.85 * pi),
                    });
                });
                frame.stroke(
                    &mouth,
                    canvas::Stroke::default()
                        .with_color(ink)
                        .with_width(1.7 * k),
                );
            }
            ReactionKind::ThumbsUp => {
                let amber = reaction_color(ReactionKind::ThumbsUp, alpha);
                let thumb = canvas::Path::new(|p| {
                    p.move_to(pt(8.2, 10.9));
                    p.bezier_curve_to(pt(9.9, 8.7), pt(10.5, 6.6), pt(10.7, 4.4));
                    p.bezier_curve_to(pt(10.9, 2.7), pt(13.6, 2.9), pt(13.4, 4.7));
                    p.line_to(pt(12.9, 8.3));
                    p.line_to(pt(18.2, 8.3));
                    p.bezier_curve_to(pt(20.3, 8.3), pt(21.3, 9.8), pt(20.9, 11.5));
                    p.line_to(pt(19.5, 18.0));
                    p.bezier_curve_to(pt(19.2, 19.4), pt(18.0, 20.4), pt(16.6, 20.4));
                    p.line_to(pt(8.2, 20.4));
                    p.close();
                });
                frame.fill(&thumb, amber);
                let cuff =
                    canvas::Path::rectangle(pt(3.2, 9.6), iced::Size::new(3.6 * k, 10.8 * k));
                frame.fill(&cuff, amber);
            }
            ReactionKind::Clap => {
                let sky = reaction_color(ReactionKind::Clap, alpha);
                for x in [5.2, 13.2] {
                    let mitten = canvas::Path::new(|p| {
                        p.rounded_rectangle(
                            pt(x, 9.0),
                            iced::Size::new(5.6 * k, 10.6 * k),
                            iced::border::Radius::from(2.8 * k),
                        )
                    });
                    frame.fill(&mitten, sky);
                }
                for radius in [2.6f32, 4.2, 5.8] {
                    let accent = canvas::Path::new(|p| {
                        p.arc(canvas::path::Arc {
                            center: pt(12.0, 8.8),
                            radius: radius * k,
                            start_angle: iced::Radians(1.15 * pi),
                            end_angle: iced::Radians(1.85 * pi),
                        });
                    });
                    frame.stroke(
                        &accent,
                        canvas::Stroke::default()
                            .with_color(sky)
                            .with_width(1.1 * k),
                    );
                }
            }
        }

        vec![frame.into_geometry()]
    }
}

/// A gesture as a sized canvas widget.
fn reaction_icon<'a>(kind: ReactionKind, size: f32, alpha: f32) -> Element<'a, Message> {
    canvas::Canvas::new(ReactionIcon::new(kind, size).with_alpha(alpha))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .into()
}

/// A publisher's card when their camera has no picture yet: their initials in
/// an avatar circle, centred, with their display name underneath. The enclosing
/// `style::tile_absent` container supplies the tile background and visible
/// border, so the cell reads as a participant rather than a hole in the grid or a
/// raw black rectangle; no fake picture is drawn. The circle and ink follow the
/// mode (`style::tile_avatar`/`style::tile_ink`): a white disc with dark initials
/// on the light tile, the slate disc with light initials at night.
fn placeholder_card<'a>(tokens: Tokens, card: &tile::Placeholder) -> Element<'a, Message> {
    let avatar = container(text(card.initials()).size(26))
        .width(Length::Fixed(64.0))
        .height(Length::Fixed(64.0))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_| style::tile_avatar(tokens));
    container(
        column![
            avatar,
            text(one_line(&card.name))
                .size(12)
                .color(color(tokens.text_muted)),
        ]
        .spacing(size::S1)
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .into()
}

/// One cell: the frame, filling its bounds.
///
/// `shader` lays out like any other widget, and the primitive gets the viewport
/// iced assigns it, so the tile fits its cell exactly as the image did. The
/// cover crop that `ContentFit::Cover` used to do is `tile::cover_scale`, in the
/// shader's texture coordinates.
///
/// In fullscreen the picture is the window, so the cell is not a card: no
/// radius, no fill (see [`picture_style`]). The id is the box the headless
/// layout test measures against the window.
fn tile_cell<'a>(tokens: Tokens, tile: Tile, fullscreen: bool) -> Element<'a, Message> {
    container(shader(tile).width(Length::Fill).height(Length::Fill))
        .id(stage_picture_id())
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| picture_style(tokens, fullscreen))
        .into()
}

/// The Stage picture's container, for the headless layout tests.
pub(crate) fn stage_picture_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-stage-picture")
}

/// The fullscreen HUD's Pen toggle, for the headless layout tests: the dock
/// (the pen's usual entry) is hidden in fullscreen, so the HUD is the only way in.
pub(crate) fn stage_hud_pen_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-stage-hud-pen")
}

/// The box the whole Stage widget gets in the windowed layout (its picture,
/// the floating bar and the camera strip). A test compares the picture's box
/// with this one, so "the picture takes the Stage" is measured against the
/// real area rather than inferred from the window.
pub(crate) fn stage_area_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-stage-area")
}

/// The pure-black field under a fullscreen Stage, so a test can prove the
/// black layer really spans the window.
pub(crate) fn fullscreen_field_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-fullscreen-field")
}

/// The Stage picture's frame: the Stage's rounded card while windowed, and
/// nothing at all in fullscreen - the picture is the window there, so a 22 px
/// radius would clip its corners and show the desktop through them.
fn picture_style(tokens: Tokens, fullscreen: bool) -> iced::widget::container::Style {
    if fullscreen {
        style::stage_clear(tokens)
    } else {
        style::tile(tokens)
    }
}

/// Whether the "echo cancellation off - use headphones" banner is shown.
/// A canceller that actually cancels (`nlms`, `aec3`) makes the warning false.
///
/// Pure and independent of the view so the gate is testable without rendering:
/// the banner is about the audio path the media thread selected, so it stands
/// only when a microphone is live, the participant has not acknowledged, and no
/// canceller is running.
pub fn echo_warning_visible(
    mic_present: bool,
    headphones_ack: bool,
    aec: crate::media::AecChoice,
) -> bool {
    mic_present && !headphones_ack && !aec.cancels_echo()
}

/// The longest window title the picker row and the active-share sentence draw
/// before cutting to an ellipsis. Wider than a presenter name because a title is
/// the only thing that tells two windows apart, but still one line so a
/// path-like title cannot stretch the row.
const WINDOW_TITLE_MAX: usize = 60;

/// A window's title cut to one line for the picker row and the active-share
/// status. The capture backend already collapses it to one line; a very long
/// title is cut to [`WINDOW_TITLE_MAX`] on a character boundary.
fn window_title(title: &str) -> String {
    let title = title.split(['\r', '\n']).next().unwrap_or("");
    if title.chars().count() <= WINDOW_TITLE_MAX {
        return title.to_string();
    }
    let mut cut: String = title.chars().take(WINDOW_TITLE_MAX).collect();
    cut.push_str("...");
    cut
}

/// The dock's sentence for one picker row, in the meeting's language: the
/// backend reports only numbers and flags, so a Vietnamese session does not get
/// an English picker.
fn target_label(lang: Lang, label: &TargetLabel) -> String {
    match label {
        TargetLabel::WholeScreen => i18n::t(lang, K::RoomShareDisplayWhole).to_string(),
        TargetLabel::Monitor {
            number,
            size,
            primary,
        } => {
            let name = match size {
                Some((width, height)) => format!("{width}x{height}"),
                // A size read that failed still names the display by its row.
                None => i18n::fill(
                    i18n::t(lang, K::RoomShareDisplayNumbered),
                    &[("number", number.to_string())],
                ),
            };
            if *primary {
                format!("{name} ({})", i18n::t(lang, K::RoomShareDisplayPrimary))
            } else {
                name
            }
        }
        TargetLabel::Window { title, .. } => window_title(title),
        TargetLabel::BrowserTab {
            browser_name,
            tab_title,
            ..
        } => format!("[{browser_name}] {}", window_title(tab_title)),
    }
}

/// The `widget::Id` of the floating reaction picker, so a UI test can find it.
pub(crate) fn reaction_picker_id() -> iced::widget::Id {
    iced::widget::Id::from("reaction-picker")
}

/// The `widget::Id` of one gesture's button inside the picker (`reaction-1`
/// .. `reaction-4`, in the proto's own numbering), so a test presses the
/// gesture by name rather than by position.
pub(crate) fn reaction_button_id(kind: ReactionKind) -> iced::widget::Id {
    iced::widget::Id::from(format!("reaction-{}", kind.to_u8()))
}

/// The floating reaction picker: one pill per gesture, drawn over the meeting
/// near the dock (the same Stack-over-body shape the share picker uses, at the
/// bottom instead of centred). A press sends the gesture and closes the
/// picker; the SFU's broadcast is what draws the badge, so the picker makes
/// no local claim about delivery. The gestures are the embedded Fluffy clay
/// glyphs - the same art the web prototype draws - at the prototype's 40 px,
/// with their names in tooltips.
fn reaction_picker_overlay<'a>(tokens: Tokens, lang: Lang) -> Element<'a, Message> {
    let mut gestures = row![].spacing(size::S2).align_y(Alignment::Center);
    for (kind, key) in [
        (ReactionKind::ThumbsUp, K::ReactionThumbsUp),
        (ReactionKind::Clap, K::ReactionClap),
        (ReactionKind::Heart, K::ReactionHeart),
        (ReactionKind::Laugh, K::ReactionLaugh),
    ] {
        gestures = gestures.push(
            container(tip(
                button(svg_icon(fluffy_reaction(kind), 40.0))
                    .padding(size::S1)
                    .on_press(Message::SendReaction(kind))
                    .style(move |_, status| style::segment(tokens, status, false)),
                i18n::t(lang, key),
                tooltip::Position::Top,
            ))
            .id(reaction_button_id(kind)),
        );
    }
    let card = container(
        column![
            text(i18n::t(lang, K::RoomReactions))
                .size(12)
                .color(color(tokens.text_muted)),
            gestures,
        ]
        .spacing(size::S2),
    )
    .padding(size::S3)
    .style(move |_| style::card(tokens))
    .id(reaction_picker_id());
    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(size::S6)
        .align_x(iced::alignment::Horizontal::Center)
        .align_y(iced::alignment::Vertical::Bottom)
        .into()
}

/// The Fluffy glyph for one gesture: the picker's art, embedded in the crate.
fn fluffy_reaction(kind: ReactionKind) -> Icon {
    match kind {
        ReactionKind::ThumbsUp => Icon::FluffyThumbsUp,
        ReactionKind::Clap => Icon::FluffyClap,
        ReactionKind::Heart => Icon::FluffyHeart,
        ReactionKind::Laugh => Icon::FluffyLaugh,
    }
}

/// The overflow lane: reactions from senders with no decoded tile on screen
/// (and from placeholder cards), listed above the dock. Latest four, each with
/// the sender's roster name and its gesture. `None` when every live reaction
/// is anchored on a tile or nothing is live.
fn reaction_lane<'a>(tokens: Tokens, app: &'a App) -> Option<Element<'a, Message>> {
    let meeting = app.meeting.as_ref()?;
    // Only a decoded Picture tile anchors a badge (see grid_stage); a
    // placeholder card has no picture corner, so its sender rides here too.
    let cells = meeting.tiles();
    let visible: Vec<&str> = cells
        .iter()
        .filter_map(|cell| match cell {
            GalleryTile::Picture(named) if !named.participant_id.is_empty() => {
                Some(named.participant_id.as_str())
            }
            _ => None,
        })
        .collect();
    let (_, overflow) = app.reaction_overlay.partition(&visible);
    if overflow.is_empty() {
        return None;
    }
    // The overlay keeps arrival order and caps itself at
    // MAX_ACTIVE_REACTIONS; the lane shows the latest four of the overflow.
    let latest = &overflow[overflow.len().saturating_sub(4)..];
    let mut lane = column![].spacing(size::S1).align_x(Alignment::Start);
    for reaction in latest.iter().copied() {
        let name = app
            .roster
            .iter()
            .find(|entry| entry.participant_id == reaction.participant_id)
            .map(|entry| entry.name.clone())
            .unwrap_or_else(|| reaction.participant_id.clone());
        lane = lane.push(
            container(
                row![
                    reaction_icon(reaction.kind, 14.0, 0.9),
                    text(one_line(&name)).size(11)
                ]
                .spacing(size::S1)
                .align_y(Alignment::Center),
            )
            .padding([size::S1, size::S2])
            .style(move |_| style::badge(tokens)),
        );
    }
    Some(lane.into())
}

/// The dock microphone level: the prototype's four-bar equalizer over a red
/// level baseline. The number comes from the media handle's lock-free slot, so a
/// redraw is the only cost of drawing it. The baseline carries the fill's id and
/// its width is the level, so a test measures the level itself; the four bars
/// light as the level passes them.
fn mic_meter(tokens: Tokens, level: f32) -> Element<'static, Message> {
    // The meter's drawn width, in logical pixels, and the prototype's four bar
    // heights (`.mic-meter span`).
    const WIDTH: f32 = 56.0;
    const BARS: [f32; 4] = [6.0, 11.0, 8.0, 12.0];
    let level = level.clamp(0.0, 1.0);
    let lit = (level * BARS.len() as f32).round() as usize;
    let mut bars = row![]
        .spacing(3.0)
        .align_y(Alignment::End)
        .height(Length::Fixed(12.0));
    for (index, height) in BARS.iter().enumerate() {
        bars = bars.push(
            container(
                iced::widget::Space::new()
                    .width(Length::Fixed(2.5))
                    .height(Length::Fixed(*height)),
            )
            .style(move |_| {
                if index < lit {
                    style::meter_fill(tokens)
                } else {
                    style::meter_track(tokens)
                }
            }),
        );
    }
    let baseline = container(
        row![
            container(iced::widget::Space::new().height(Length::Fill))
                .width(Length::Fixed(WIDTH * level))
                .id(dock_control_id("mic-meter-fill"))
                .style(move |_| style::meter_fill(tokens)),
            iced::widget::Space::new().width(Length::Fill),
        ]
        .height(Length::Fill),
    )
    .width(Length::Fixed(WIDTH))
    .height(Length::Fixed(2.0))
    .style(move |_| style::meter_track(tokens));
    container(column![bars, baseline].spacing(2.0))
        .padding([size::S1, size::S2])
        .width(Length::Fixed(WIDTH + 2.0 * size::S2))
        .height(Length::Fixed(24.0))
        .id(dock_control_id("mic-meter"))
        .style(move |_| style::glass_pill(tokens))
        .into()
}

/// A duration as the dock's tabular HH:MM:SS clock: every field zero-padded to
/// two digits, so the row never shifts as the seconds tick.
fn format_hms(ms: u64) -> String {
    let total = ms / 1000;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total / 60) % 60,
        total % 60
    )
}

/// The dock microphone's face from the send path's reply: the label (the action
/// a press takes), whether the control reads "off" (the dashed red pill) and its
/// glyph. Pure, so the three states - sending, self-muted, host-muted - are
/// pinned without a window; the icon-only button draws exactly this.
fn mic_face(mic: crate::media::MicReply) -> (K, bool, Icon) {
    if !mic.control_enabled {
        (K::RoomMicHostMuted, true, Icon::MicOff)
    } else if !mic.sending {
        // Down for any reason - a self-mute, or an allow-mode host mute the
        // participant may still spend - so the action is to unmute.
        (K::RoomMicUnmute, true, Icon::MicOff)
    } else {
        (K::RoomMicMute, false, Icon::Mic)
    }
}

/// The camera toggle's face: the label is the action, and an off camera draws
/// the dashed pill with the crossed-out glyph.
fn cam_face(on: bool) -> (K, bool, Icon) {
    if on {
        (K::RoomCam, false, Icon::Cam)
    } else {
        (K::RoomCamOff, true, Icon::CamOff)
    }
}

/// The hand control's label: the action a press takes.
fn hand_label(raised: bool) -> K {
    if raised {
        K::RoomLowerHand
    } else {
        K::RoomRaiseHand
    }
}

/// The dock's state that is not a control's own: the roster count, the unread
/// chat, the invite-copy feedback, and what the surrounding layout is doing.
/// Bundled so the dock's long argument list grows by one, not by six.
struct DockMeta {
    /// The room's roster size, for the Participants badge.
    people: usize,
    /// Unread chat lines, for the dot on the Chat control.
    chat_unread: usize,
    /// Whether the last copy was the invite link, so the button reads
    /// "Copied!" for the same window the model keeps it.
    copied: bool,
    /// Whether there is an invitation link to copy at all (`app.share`).
    invite_link: bool,
    /// Whether the side drawer is open: the right cluster is hidden then, so
    /// the dock never overflows the narrowed stage.
    panel_open: bool,
    /// Whether the window is fullscreen, for the layout control.
    fullscreen: bool,
}

/// The floating dock. Leaving is the one control a meeting cannot do without.
/// The microphone control appears only when the media thread reported one — a
/// subscribe-only meeting (a receiver, or the budget grid) has no microphone to
/// mute, so it shows no control it cannot back. Its label and colour come from
/// the send path's own [`crate::media::MicReply`], so the button says what the
/// capture will actually do: red and "Unmute" while muted, plain and "Mute"
/// while sending, and disabled under a strict host mute the participant cannot
/// clear. The name on the left is the participant's own.
///
/// The bar is the prototype's three-zone dock: the clock and level at the left,
/// the glass control pill in the middle, and the collab cluster at the right.
#[allow(clippy::too_many_arguments)]
fn dock<'a>(
    tokens: Tokens,
    lang: Lang,
    meeting: &'a Meeting,
    headphones_ack: bool,
    // The live capture level, `0.0..=1.0`, for the meter (`app.mic_level`), and
    // whether push-to-talk is held, so the cue reads "Talking" (`app.ptt_active`).
    mic_level: f32,
    ptt_active: bool,
    // This client's own hand, optimistic on the model (`app.hand_raised`).
    hand_raised: bool,
    // Whether the reaction picker is open (`app.reactions_picker_open`), so
    // the control reads pressed while its pill is up.
    reactions_open: bool,
    screen: Option<&'a crate::media::ScreenReply>,
    // The system-audio side of this client's own share, from the media thread
    // (`app.share_audio`), drawn beside the name while the share is live.
    share_audio: Option<&'a crate::media::ShareAudioReply>,
    share_targets: &'a [(CaptureTarget, TargetLabel)],
    share_target: &'a CaptureTarget,
    // Whether the whiteboard sheet is open (`app.wb.open`, so its control
    // reads pressed) and whether opening it is blocked right now (another
    // peer presents and this client is not host/owner — see
    // `crate::whiteboard::open_blocked`).
    wb_open: bool,
    wb_blocked: bool,
    // Whether the always-on pen is armed (`app.pen.armed`): the Pen control
    // reads pressed and the floating pen dock is drawn only then.
    pen_armed: bool,
    // Breakout rooms: whether the control is drawn at all (a host always; a
    // member only while the session lets them act) and whether the manager
    // panel is open.
    breakout_visible: bool,
    breakout_open: bool,
    // The right cluster's badges and the invite feedback; see [`DockMeta`].
    meta: DockMeta,
) -> Element<'a, Message> {
    let mic = match meeting.mic {
        Some(mic) => {
            let (label, off, icon) = mic_face(mic);
            let press = mic.control_enabled.then_some(Message::ToggleMic);
            // The id stays on the pill itself (not the meter beside it), so a
            // test that presses the microphone presses the button, and the
            // meter keeps its own ids.
            Some(
                container(split_control(tokens, lang, icon, off, label, press))
                    .id(dock_control_id("mic")),
            )
        }
        None => None,
    };

    // The camera control, the video twin of the microphone's: present only when
    // the media thread reported a supervisor, so a build with no camera backend
    // (or a subscribe-only meeting) shows no control it cannot back. The label is
    // the action, from the supervisor's own state — F9's transitions are visible
    // here: the control offers to turn the camera on while it is `Off` or
    // `Paused`, and flips back by itself once a lost device recovers within its
    // attempt budget.
    let cam = meeting.camera.as_ref().map(|camera| {
        let (label, off, icon) = cam_face(camera.is_on());
        container(split_control(
            tokens,
            lang,
            icon,
            off,
            label,
            Some(Message::ToggleCam),
        ))
        .id(dock_control_id("cam"))
    });

    // The raise/lower hand control. Present once a live room exists — there is a
    // socket to tell — and absent on the synthetic grid the way the microphone
    // and camera controls are. Its label is the action the press takes, and its
    // pressed tint follows this client's own hand.
    let hand = meeting.live.as_ref().map(|_| {
        let label = hand_label(hand_raised);
        container(dock_toggle(
            tokens,
            lang,
            Icon::Hand,
            label,
            Some(Message::ToggleHand),
            !hand_raised,
        ))
        .id(dock_control_id("hand"))
    });
    // The Reactions control: present once a live room exists (a socket to
    // send on), like the hand beside it. It toggles the picker pill; the
    // gesture press inside sends.
    let reactions = meeting.live.as_ref().map(|_| {
        container(dock_toggle(
            tokens,
            lang,
            Icon::React,
            K::RoomReactions,
            Some(Message::ToggleReactions),
            !reactions_open,
        ))
        .id(dock_control_id("reactions"))
    });
    // The whiteboard control: present once a live room exists, like the hand
    // and reactions beside it. While another peer is presenting and this
    // client is not host/owner it is drawn disabled with its cue (the
    // server refuses Open while a screen is authorized), so a press that
    // could only be refused is never offered as live.
    let whiteboard = meeting.live.as_ref().map(|_| {
        let label = if wb_blocked {
            K::WbBlocked
        } else {
            K::WbWhiteboard
        };
        let press = (!wb_blocked).then_some(Message::Whiteboard(WbMsg::Toggle));
        container(dock_toggle(tokens, lang, Icon::Wb, label, press, !wb_open))
            .id(dock_control_id("whiteboard"))
    });
    // The always-on pen: while the floating dock is hidden this is the only
    // way in. Pressed = armed; pressing again puts the dock away and leaves
    // the ink layer inert (existing strokes stay on screen).
    let pen = container(dock_toggle(
        tokens,
        lang,
        Icon::Pen,
        K::WbPen,
        Some(Message::Pen(PenMsg::Tool(PenTool::Pen))),
        !pen_armed,
    ))
    .id(dock_control_id("pen"));
    // The Breakout Rooms control: present for a host from the moment a room is
    // live (it is the way to open a session at all), and for a member only
    // while a session is active and lets them act.
    let breakout = breakout_visible.then(|| {
        container(dock_toggle(
            tokens,
            lang,
            Icon::Breakout,
            K::BreakoutDock,
            Some(Message::Breakout(BreakoutMsg::ToggleManager)),
            !breakout_open,
        ))
        .id(dock_control_id("breakout"))
    });
    // The screen-share control, the third of the dock's publisher switches.
    // Present whenever the media thread reports a share state: pressable when a
    // screen m-line was offered, and disabled when this deployment cannot back
    // one (no capture, or no publisher). The label is the action the send
    // thread will take, from its own last report; while a claim is in flight it
    // says so and the
    // control refuses a second press, so a double click cannot queue two claims.
    let share = screen.map(|screen| {
        let (label, active) = if screen.claiming {
            (K::RoomShareStarting, false)
        } else if screen.sharing {
            (K::RoomShareStop, true)
        } else {
            (K::RoomShare, false)
        };
        // Kept pressable while idle even when this build cannot back a share:
        // the app answers such a press with a transient notice instead of
        // leaving a dead control or a permanent status line on the dock.
        let press = (!screen.claiming).then_some(Message::ToggleShare);
        let control = if active {
            dock_live_toggle(tokens, lang, Icon::Share, label, press)
        } else {
            dock_toggle(tokens, lang, Icon::Share, label, press, true)
        };
        container(control).id(dock_control_id("share"))
    });

    // One line of share feedback, above the controls it explains rather than in
    // a log the person who pressed Share never reads. A failure or a live share
    // outranks the floor-busy note, and every sentence is a single line (only the
    // reason's first line) so the dock cannot grow into a second row of chrome.
    let action = share_status_action(screen);
    let share_status: Option<Element<'a, Message>> = match screen {
        Some(screen) if screen.error.is_some() => {
            let reason = screen
                .error
                .as_deref()
                .unwrap_or_default()
                .split(['\r', '\n'])
                .next()
                .unwrap_or_default();
            Some(dock_status_line(
                tokens,
                lang,
                i18n::fill(
                    i18n::t(lang, K::RoomShareError),
                    &[("reason", reason.to_string())],
                ),
                action.clone(),
                true,
            ))
        }
        // A window share that ended because its window closed: the share is
        // over, but nothing failed, so the sentence is neutral ink with the same
        // Dismiss the failure line offers.
        Some(screen) if screen.target_closed => Some(dock_status_line(
            tokens,
            lang,
            i18n::t(lang, K::RoomShareWindowClosed).to_string(),
            action.clone(),
            false,
        )),
        // A browser-tab share that ended because its tab closed: like the
        // closed window above, the share is over but nothing failed.
        Some(screen) if screen.tab_closed => Some(dock_status_line(
            tokens,
            lang,
            i18n::t(lang, K::RoomShareTabClosed).to_string(),
            action.clone(),
            false,
        )),
        // A tab share switched away from its tab: still sharing, but paused,
        // and its sentence offers the way back to the shared tab.
        Some(screen) if screen.tab_paused => Some(dock_status_line(
            tokens,
            lang,
            i18n::t(lang, K::RoomShareTabPaused).to_string(),
            action.clone(),
            false,
        )),
        // The status is an indicator only: the dock's share control, right of
        // it, is the single Stop action. An action button here too is what made
        // two "Stop sharing" buttons sit on the bar at once. The sentence names
        // the target the share was started on, when the picker's rows still know
        // it; a stale list falls back to the plain "you are sharing" line.
        Some(screen) if screen.sharing => {
            let sentence = share_targets
                .iter()
                .find(|(target, _)| target == share_target)
                .map(|(_, label)| {
                    i18n::fill(
                        i18n::t(lang, K::RoomShareSharingTarget),
                        &[("name", target_label(lang, label))],
                    )
                })
                .unwrap_or_else(|| i18n::t(lang, K::RoomShareSharing).to_string());
            Some(dock_status_line(
                tokens,
                lang,
                sentence,
                action.clone(),
                false,
            ))
        }
        // A meeting with no screen source no longer carries a permanent status
        // line on the dock: pressing the share control raises a transient
        // notice (`app::toggle_share` -> `RoomShareUnavailable`).
        // Floor awareness: another participant holds the presenter slot and this
        // client cannot see their Stage (the presenter is not one of its
        // subscribers), so naming them here is the only place the room's state
        // shows. When the Stage is on screen its own bar already says who.
        _ => meeting
            .live
            .as_ref()
            .filter(|live| live.share.presenter.is_some() && !meeting.is_presenting())
            .and_then(|live| presenter_label(live.share.presenter.as_deref(), &live.layout))
            .map(|name| {
                dock_status_line(
                    tokens,
                    lang,
                    i18n::fill(i18n::t(lang, K::StageSharing), &[("name", name)]),
                    action.clone(),
                    false,
                )
            }),
    };

    let leave = container(dock_leave_toggle(tokens, lang, Message::LeaveMeeting))
        .id(dock_control_id("leave"));
    // The directive's "headset-only mode with a visible warning", made visible.
    // The shipped canceller is now AEC3, so the banner is off by default; it is
    // about the audio path the media thread actually selected, so it stands only
    // under the explicit `OPENROOM_AEC=off`/`headset-only` opt-out (`NoCanceller`).
    // Present exactly when a microphone is: a subscribe-only meeting has nothing
    // to warn about. The participant can acknowledge it ("I'm on headphones"),
    // which hides the line for the rest of this meeting — the warning is a
    // statement about the audio path, not a script aimed at someone who already
    // listened.
    let echo_off: Option<Element<'a, Message>> =
        if echo_warning_visible(meeting.mic.is_some(), headphones_ack, meeting.aec) {
            Some(
                row![
                    text(i18n::t(lang, K::RoomEchoOff))
                        .size(12)
                        .color(color(tokens.danger)),
                    button(text(i18n::t(lang, K::RoomHeadphonesAck)).size(11))
                        .padding([size::S1, size::S2])
                        .on_press(Message::AckHeadphones)
                        .style(move |_, status| style::dock_button(tokens, status, true)),
                ]
                .spacing(size::S2)
                .align_y(Alignment::Center)
                .into(),
            )
        } else {
            None
        };

    // The system-audio cue: a compact press drawn only while this client's own
    // share is live *and* the media thread reported a capture backend. It reads
    // the thread's last reply — the failure's own sentence when one failed
    // (small, muted), "on" while the capture is mixed into the outbound audio,
    // and "off" otherwise. With no backend a press would be a control that
    // cannot work, so the dock draws the same localized sentence the picker
    // does and no cue at all, exactly as the picker disables its checkbox.
    let share_audio_cue: Option<Element<'a, Message>> = if screen.is_some_and(|s| s.sharing) {
        if share_audio.is_some_and(|r| r.available) {
            let (sentence, muted) = share_audio_cue_label(lang, share_audio);
            let label = if muted {
                text(sentence).size(11).color(color(tokens.text_muted))
            } else {
                text(sentence).size(11)
            };
            let cue = container(
                button(label)
                    .padding([size::S1, size::S2])
                    .on_press(Message::ToggleShareAudio)
                    .style(move |_, status| style::outlined(tokens, status)),
            )
            .id(dock_share_audio_id());
            Some(cue.into())
        } else {
            Some(
                text(i18n::t(lang, K::RoomShareSystemAudioUnavailable))
                    .size(11)
                    .color(color(tokens.text_muted))
                    .into(),
            )
        }
    } else {
        None
    };

    // -- the three zones -----------------------------------------------------
    // Left: who is here, the meeting clock, and the microphone's own level and
    // shortcut cue. The prototype's `.dock-left`.
    let mut left = row![].spacing(size::S2).align_y(Alignment::Center);
    left = left.push(text(&meeting.name).size(12));
    if let Some(live) = &meeting.live {
        let elapsed = crate::app::reaction_now_ms().saturating_sub(live.joined_ms);
        left =
            left.push(container(text(format_hms(elapsed)).size(12)).id(dock_control_id("clock")));
    }
    if let Some(mic) = meeting.mic {
        left = left.push(mic_meter(tokens, mic_level));
        // The push-to-talk cue belongs with the meter, and only while talking
        // is the participant's to do: a strict host mute disables the control,
        // so a cue beside it would name a shortcut that does nothing.
        if mic.control_enabled {
            let (cue_key, cue_ink) = if ptt_active {
                (K::RoomPttTalking, tokens.text)
            } else {
                (K::RoomPttHint, tokens.text_muted)
            };
            left = left.push(text(i18n::t(lang, cue_key)).size(10).color(color(cue_ink)));
        }
    }
    // The system-audio cue sits with the level, not among the switches: it is
    // a state readout of the running share, not another control.
    if let Some(cue) = share_audio_cue {
        left = left.push(cue);
    }

    // Centre: the glass control pill. The mic and camera splits lead, the
    // publisher switches follow, and Leave keeps its lacquer at the end.
    let sep = || -> Element<'a, Message> {
        container(
            iced::widget::Space::new()
                .width(Length::Fixed(1.0))
                .height(Length::Fixed(22.0)),
        )
        .style(move |_| style::split_hairline(tokens))
        .into()
    };
    let mut pill = row![mic, cam].spacing(size::S1).align_y(Alignment::Center);
    pill = pill.push(sep());
    for control in [share, whiteboard, Some(pen), reactions, hand] {
        pill = pill.push(control);
    }
    if let Some(control) = breakout {
        pill = pill.push(sep());
        pill = pill.push(control);
    }
    pill = pill.push(sep());
    pill = pill.push(leave);
    let centre = container(pill)
        .padding([size::S1, size::S2])
        .style(move |_| style::glass_pill(tokens));

    // Right: the collab cluster (Participants with its count, Chat with its
    // unread dot, the invite copy and the layout control). Hidden while the
    // drawer is open: it would only repeat the drawer's own tabs, and the dock
    // would overflow the narrowed stage.
    let right: Element<'a, Message> = if meta.panel_open {
        iced::widget::Space::new().into()
    } else {
        let copy_icon = if meta.copied { Icon::Check } else { Icon::Link };
        let copy_press = meta
            .invite_link
            .then_some(Message::ShareCopy(CopyKind::Link));
        let copy_label = if meta.copied {
            i18n::t(lang, K::ShareCopied)
        } else {
            i18n::t(lang, K::RoomCopyInvite)
        };
        row![
            container(tip(
                button(badged_icon(
                    tokens,
                    Icon::People,
                    color(tokens.text),
                    16.0,
                    meta.people,
                ))
                .padding(size::S2)
                .on_press(Message::TogglePanel(PanelTab::People))
                .style(move |_, status| style::dock_button(tokens, status, true)),
                i18n::t(lang, K::RoomPeople),
                tooltip::Position::Top,
            ))
            .id(dock_control_id("people")),
            container(tip(
                button(dotted_icon(
                    tokens,
                    Icon::Chat,
                    color(tokens.text),
                    16.0,
                    meta.chat_unread > 0,
                ))
                .padding(size::S2)
                .on_press(Message::TogglePanel(PanelTab::Chat))
                .style(move |_, status| style::dock_button(tokens, status, true)),
                i18n::t(lang, K::RoomChat),
                tooltip::Position::Top,
            ))
            .id(dock_control_id("chat")),
            container(tip(
                button(control_icon(copy_icon, color(tokens.text), 16.0, 0.0))
                    .padding(size::S2)
                    .on_press_maybe(copy_press)
                    .style(move |_, status| style::dock_button(tokens, status, true)),
                copy_label,
                tooltip::Position::Top,
            ))
            .id(dock_control_id("copy-invite")),
            // This control is the fullscreen toggle (the Stage bar has the
            // same one): name it so, rather than promising a layout change it
            // does not make.
            container(tip(
                button(control_icon(
                    Icon::Fullscreen,
                    color(tokens.text),
                    16.0,
                    0.0,
                ))
                .padding(size::S2)
                .on_press(Message::Stage(StageMsg::SetFullscreen(!meta.fullscreen)))
                .style(move |_, status| style::dock_button(tokens, status, true)),
                i18n::t(lang, fullscreen_label(meta.fullscreen)),
                tooltip::Position::Top,
            ))
            .id(dock_control_id("layout")),
        ]
        .spacing(size::S1)
        .align_y(Alignment::Center)
        .into()
    };

    // The three-zone bar: the prototype's `1fr auto 1fr`, so the control pill
    // is centred in the dock whatever the two flanks hold.
    let bar = row![
        container(left).width(Length::FillPortion(1)),
        centre,
        container(right)
            .width(Length::FillPortion(1))
            .align_x(iced::alignment::Horizontal::Right),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    // The share status and the echo warning are lines above the controls; with
    // neither, the dock is the single row it always was, so the common case
    // costs no height.
    let mut above: Vec<Element<'a, Message>> = Vec::new();
    if let Some(line) = share_status {
        above.push(
            container(line)
                .width(Length::Fill)
                .id(dock_status_id())
                .into(),
        );
    }
    if let Some(echo) = echo_off {
        above.push(echo);
    }
    let inner: Element<'a, Message> = if above.is_empty() {
        bar.into()
    } else {
        column![column(above).spacing(size::S1), bar]
            .spacing(size::S1)
            .width(Length::Fill)
            .into()
    };

    container(inner)
        .padding(size::S2)
        .style(move |_| style::dock(tokens))
        .id(dock_id())
        .into()
}

/// The drawer's fixed width, in logical pixels (the prototype's 344 px panel).
/// The window is 980 wide, so the stage keeps roughly 590 beside it without
/// the panel crowding it. Fixed so the panel does not resize as messages
/// arrive.
const DRAWER_W: f32 = 344.0;

/// The in-meeting side drawer: the participants list or the chat transcript,
/// beside the stage rather than over it. It floats as an inset card (a margin
/// from the stage edge, the large radius, the metal edge and the float shadow),
/// with the prototype's segmented pill tabs in its head. Its tabs switch face
/// (and the active tab's own press closes the drawer, like the dock toggles).
fn drawer<'a>(tokens: Tokens, lang: Lang, app: &'a App, tab: PanelTab) -> Element<'a, Message> {
    let tabs = container(
        row![
            drawer_tab(
                tokens,
                lang,
                tab,
                PanelTab::People,
                "people",
                K::RoomPeople,
                Some(app.roster.len())
            ),
            drawer_tab(tokens, lang, tab, PanelTab::Chat, "chat", K::RoomChat, None),
        ]
        .spacing(2.0),
    )
    .padding(3.0)
    .width(Length::Shrink)
    .style(move |_| style::glass_pill(tokens))
    .id(panel_tabs_id());

    let head = row![
        tabs,
        iced::widget::Space::new().width(Length::Fill),
        tip(
            button(control_icon(Icon::Close, color(tokens.text), 14.0, 0.0))
                .padding(size::S1)
                .on_press(Message::ClosePanel)
                .style(move |_, status| style::quiet(tokens, status)),
            i18n::t(lang, K::CommonClose),
            tooltip::Position::Bottom,
        ),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let body: Element<'a, Message> = match tab {
        PanelTab::People => people_body(tokens, lang, app),
        PanelTab::Chat => chat_body(tokens, lang, app),
    };

    let card = container(column![head, body].spacing(size::S2))
        .width(Length::Fixed(DRAWER_W))
        .height(Length::Fill)
        .padding(size::S2)
        .style(move |_| style::drawer(tokens))
        .id(panel_id());
    // The floating inset: the card keeps its 344 px, and the margin around it
    // is what makes it a card on the Stage rather than a flush sidebar.
    container(card)
        .height(Length::Fill)
        .padding(iced::Padding {
            top: size::S3,
            right: size::S3,
            bottom: size::S3,
            left: 0.0,
        })
        .into()
}

/// One drawer tab: a segment button, pressed when it is the face showing,
/// with the prototype's 2 px indigo accent under the active one. The container
/// carries the `widget::Id` so a test can press a tab by its own box. Both the
/// tab and the segmented pill shrink to their content: the count badge and the
/// full Vietnamese label must stay inside the tab, never be clipped by a
/// stretched/pill-constrained width.
fn drawer_tab<'a>(
    tokens: Tokens,
    lang: Lang,
    active: PanelTab,
    tab: PanelTab,
    name: &'static str,
    key: K,
    count: Option<usize>,
) -> Element<'a, Message> {
    let pressed = active == tab;
    let mut face = row![
        text(i18n::t(lang, key))
            .size(12)
            // One line in the 344 px drawer: a tab label never wraps onto a
            // second line (which made the segmented pill change height per tab).
            .wrapping(iced::widget::text::Wrapping::None)
    ]
    .spacing(size::S1)
    .align_y(Alignment::Center);
    if let Some(count) = count {
        face = face.push(
            container(
                text(count.to_string())
                    .size(9)
                    .color(color(tokens.on_indigo)),
            )
            .padding([0.0, 3.0])
            .style(move |_| style::count_badge(tokens))
            .id(panel_tab_badge_id(name)),
        );
    }
    let accent = container(
        iced::widget::Space::new()
            .width(Length::Fill)
            .height(Length::Fixed(2.0)),
    )
    .style(move |_| {
        if pressed {
            style::tab_accent(tokens)
        } else {
            container::Style::default()
        }
    });
    container(
        column![
            button(face)
                .padding([size::S1, size::S3])
                .on_press(Message::TogglePanel(tab))
                .style(move |_, status| style::segment(tokens, status, pressed)),
            accent,
        ]
        .spacing(2.0),
    )
    .width(Length::Shrink)
    .id(panel_tab_id(name))
    .into()
}

/// The Participants face: the room count and one row per participant, with the
/// hand, speaking, muted and camera-off flags. The rows scroll; a large room does
/// not push the composer off the foot.
fn people_body<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let count = if app.roster.len() == 1 {
        i18n::t(lang, K::RoomCountOne).to_string()
    } else {
        i18n::fill(
            i18n::t(lang, K::RoomCount),
            &[("n", app.roster.len().to_string())],
        )
    };
    let mut list = column![text(count).size(12).color(color(tokens.text_muted))]
        .spacing(size::S2)
        .width(Length::Fill);
    for entry in &app.roster {
        let is_me = Some(entry.participant_id.as_str()) == app.me();
        list = list.push(roster_row(tokens, lang, app, entry, is_me));
    }
    scrollable(list).height(Length::Fill).into()
}

/// One small per-peer action: the label with the participant's name filled in,
/// and the `widget::Id` a test presses. A muted-by-host peer offers "allow to
/// speak" instead of "mute", so the control names the state it will reach.
fn host_button<'a>(
    tokens: Tokens,
    lang: Lang,
    key: K,
    name: &str,
    id_suffix: String,
    message: Message,
) -> Element<'a, Message> {
    container(
        button(
            text(i18n::fill(
                i18n::t(lang, key),
                &[("name", name.to_string())],
            ))
            .size(10),
        )
        .padding([size::S1, size::S2])
        .on_press(message)
        .style(move |_, status| style::segment(tokens, status, false)),
    )
    .id(roster_action_id(&id_suffix))
    .into()
}

/// The per-peer actions on a roster row: mute (or allow to speak), remove, and
/// — for the host alone — transfer the host role and appoint or revoke a
/// co-host. A co-host may mute and remove guests, which is what the server
/// grants them; the host-only controls stay off their screen.
fn roster_actions<'a>(
    tokens: Tokens,
    lang: Lang,
    entry: &'a openroom_proto::ws::RosterEntry,
    is_host: bool,
) -> Element<'a, Message> {
    let name = one_line(&entry.name);
    let id = entry.participant_id.clone();
    let mut actions = row![].spacing(size::S1).align_y(Alignment::Center);
    let (mic_key, mic_action) = if entry.host_muted {
        (K::RoomReleaseMember, net::ModAction::Release(id.clone()))
    } else {
        (K::RoomMuteMember, net::ModAction::Mute(id.clone()))
    };
    actions = actions.push(host_button(
        tokens,
        lang,
        mic_key,
        &name,
        format!("{id}-mic"),
        Message::Moderate(mic_action),
    ));
    actions = actions.push(host_button(
        tokens,
        lang,
        K::RoomRemoveMember,
        &name,
        format!("{id}-remove"),
        Message::ArmRemove(id.clone()),
    ));
    if is_host {
        actions = actions.push(host_button(
            tokens,
            lang,
            K::RoomMakeHost,
            &name,
            format!("{id}-host"),
            Message::Moderate(net::ModAction::MakeHost(id.clone())),
        ));
        let (cohost_key, cohost_action) = if entry.role == "cohost" {
            (
                K::RoomRevokeCohost,
                net::ModAction::MakeCoHost {
                    participant_id: id.clone(),
                    co_host: false,
                },
            )
        } else {
            (
                K::RoomMakeCohost,
                net::ModAction::MakeCoHost {
                    participant_id: id.clone(),
                    co_host: true,
                },
            )
        };
        actions = actions.push(host_button(
            tokens,
            lang,
            cohost_key,
            &name,
            format!("{id}-cohost"),
            Message::Moderate(cohost_action),
        ));
    }
    actions.into()
}

/// The removal confirmation: the question, the consequence, and the two answers.
/// Armed by `Message::ArmRemove` and cleared by either button, so a removal is
/// never a single misclick away.
fn remove_confirm<'a>(
    tokens: Tokens,
    lang: Lang,
    entry: &'a openroom_proto::ws::RosterEntry,
) -> Element<'a, Message> {
    let name = one_line(&entry.name);
    let id = entry.participant_id.clone();
    column![
        text(i18n::fill(
            i18n::t(lang, K::RoomRemoveTitle),
            &[("name", name.clone())],
        ))
        .size(11),
        text(i18n::t(lang, K::RoomRemoveBody))
            .size(10)
            .color(color(tokens.text_muted)),
        row![
            container(
                button(text(i18n::t(lang, K::RoomRemoveConfirm)).size(10))
                    .padding([size::S1, size::S2])
                    .on_press(Message::Moderate(net::ModAction::Remove(id.clone())))
                    // Removing someone is a danger confirmation: bright red.
                    .style(move |_, status| style::filled(tokens, status)),
            )
            .id(remove_confirm_id(&id)),
            container(
                button(text(i18n::t(lang, K::RoomRemoveCancel)).size(10))
                    .padding([size::S1, size::S2])
                    .on_press(Message::CancelRemove)
                    .style(move |_, status| style::segment(tokens, status, false)),
            )
            .id(remove_cancel_id(&id)),
        ]
        .spacing(size::S1),
    ]
    .spacing(size::S1)
    .width(Length::Fill)
    .into()
}

/// One roster row: the name (marked for this client), the role, and the
/// participant's flags. A speaking row is tinted, so the active speaker is
/// visible in the list as well as on the grid.
fn roster_row<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    entry: &'a openroom_proto::ws::RosterEntry,
    is_me: bool,
) -> Element<'a, Message> {
    let role_key = match entry.role.as_str() {
        "host" => K::RoomRoleHost,
        "cohost" => K::RoomRoleCohost,
        _ => K::RoomRoleGuest,
    };
    let name = if is_me {
        format!("{} ({})", one_line(&entry.name), i18n::t(lang, K::RoomYou))
    } else {
        one_line(&entry.name)
    };
    let mut flags: Vec<&'static str> = Vec::new();
    if entry.hand_raised {
        flags.push(i18n::t(lang, K::RoomHandRaised));
    }
    if entry.speaking && !entry.mic_muted {
        flags.push(i18n::t(lang, K::RoomSpeaking));
    }
    if entry.mic_muted {
        flags.push(i18n::t(lang, K::RoomMuted));
    }
    if entry.camera_off {
        flags.push(i18n::t(lang, K::RoomCamOffFlag));
    }

    let speaking = entry.speaking && !entry.mic_muted;
    let mut body = column![
        row![
            text(name).size(13),
            text(i18n::t(lang, role_key))
                .size(11)
                .color(color(tokens.text_muted)),
            iced::widget::Space::new().width(Length::Fill),
            text(flags.join(" · "))
                .size(11)
                .color(color(tokens.text_muted)),
        ]
        .spacing(size::S1)
        .align_y(Alignment::Center)
        .width(Length::Fill)
    ]
    .spacing(size::S1)
    .width(Length::Fill);

    // A moderator acts on everyone but themselves - a co-host on guests only, the
    // rule the server enforces. The target's role gates the row too, so the UI
    // never draws a control the server would refuse.
    let can_moderate = app.my_role().is_some_and(Role::can_moderate);
    let is_host = app.my_role() == Some(Role::Host);
    let target_is_guest = entry.role == "guest";
    if can_moderate && !is_me && (is_host || target_is_guest) {
        if app.remove_pending.as_deref() == Some(entry.participant_id.as_str()) {
            body = body.push(remove_confirm(tokens, lang, entry));
        } else {
            body = body.push(roster_actions(tokens, lang, entry, is_host));
        }
    }

    container(body)
        .padding([size::S1, size::S2])
        .width(Length::Fill)
        .style(move |_| {
            if speaking {
                style::inset(tokens)
            } else {
                container::Style::default()
            }
        })
        .into()
}

/// The Chat face: the transcript (scrolling) over the file cards and a composer
/// row. Empty until the first line; the placeholder says so rather than showing
/// a blank panel.
fn chat_body<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let mut transcript = column![].spacing(size::S2).width(Length::Fill);
    if app.chat.is_empty() {
        transcript = transcript.push(
            text(i18n::t(lang, K::RoomChatEmpty))
                .size(12)
                .color(color(tokens.text_muted)),
        );
    }
    for line in &app.chat {
        transcript = transcript.push(chat_line_row(tokens, line));
    }
    let list = scrollable(transcript).height(Length::Fill);

    let composer = row![
        button(text(i18n::t(lang, K::RoomFileAttach)).size(12))
            .padding([size::S1, size::S2])
            .on_press(Message::FilePick)
            .style(move |_, status| style::outlined(tokens, status)),
        text_input(i18n::t(lang, K::RoomChatPlaceholder), &app.chat_input)
            .on_input(Message::ChatInput)
            .on_submit(Message::ChatSubmit)
            .padding([size::S1, size::S2])
            .id(chat_input_id())
            .width(Length::Fill),
        button(text(i18n::t(lang, K::RoomChatSend)).size(12))
            .padding([size::S1, size::S3])
            .on_press(Message::ChatSubmit)
            .style(move |_, status| style::outlined(tokens, status)),
    ]
    .spacing(size::S1)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    // The shared files, in file-id order, above the composer: a bounded
    // scroll area so a long list never pushes the input off the drawer.
    let cards: Vec<Element<'a, Message>> = app
        .files
        .catalog
        .iter()
        .map(|offer| file_card(tokens, lang, app, offer))
        .collect();
    let mut body = column![list]
        .spacing(size::S2)
        .height(Length::Fill)
        .width(Length::Fill);
    if !cards.is_empty() {
        body = body.push(
            container(
                scrollable(column(cards).spacing(size::S1).width(Length::Fill))
                    .height(Length::Shrink),
            )
            .max_height(160.0)
            .width(Length::Fill),
        );
    } else {
        body = body.push(
            text(i18n::t(lang, K::RoomFileDropHint))
                .size(10)
                .color(color(tokens.text_muted)),
        );
    }
    // A refused file action's one-line reason (e.g. a Download press before
    // the files channel is open): the card itself stays Available.
    if let Some(notice) = &app.files.notice {
        body = body.push(text(one_line(notice)).size(10).color(color(tokens.danger)));
    }
    body.push(composer).into()
}

/// Whether an offer is this client's own: its sender id is this participant's
/// proto id. The sender side of a file card is drawn from this, not from the
/// catalog status (which never moves for one's own offer).
fn offer_is_mine(app: &App, offer: &FileOffer) -> bool {
    app.me()
        .is_some_and(|me| sender_id_for_participant(me) == offer.sender_id)
}

/// One file card: the sanitized name, its size and sender, a red warning for a
/// dangerous extension, and the controls of its state.
///
/// Receiver side: Download while available; a progress bar with its percentage
/// and Cancel while downloading; Saved with Show in folder when completed; the
/// reason when failed; a muted word when the sender left or withdrew. Sender
/// side (this client's own offer): the sharing badge with the number of live
/// uploads of it, and Withdraw.
fn file_card<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    offer: &'a FileOffer,
) -> Element<'a, Message> {
    let mine = offer_is_mine(app, offer);
    let mut head = row![
        text(one_line(&offer.name)).size(12),
        iced::widget::Space::new().width(Length::Fill),
        text(human_size(offer.size_bytes))
            .size(10)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S1)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    if offer.dangerous {
        // Remote metadata selected this badge: a file whose extension runs
        // code when opened says so before its Download button.
        head = head.push(
            text(i18n::t(lang, K::RoomFileDangerous))
                .size(10)
                .color(color(tokens.danger)),
        );
    }
    let mut body = column![
        head,
        text(one_line(&offer.sender_name))
            .size(10)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S1)
    .width(Length::Fill);

    // The status area is one mapping for both sides (see [`file_card_action`]):
    // an own offer that is still up shows the sharing badge and Withdraw, a
    // withdrawn one shows the muted status - never Withdraw again - and a
    // peer's offer shows the download controls.
    let active_uploads = if mine {
        app.files
            .outgoing
            .values()
            .filter(|transfer| transfer.file_id == offer.file_id)
            .count()
    } else {
        0
    };
    match file_card_action(offer, mine, active_uploads) {
        FileCardAction::Sharing { active_uploads } => {
            let mut sender_row = row![].spacing(size::S1).align_y(Alignment::Center);
            if active_uploads > 0 {
                sender_row = sender_row.push(
                    text(i18n::fill(
                        i18n::t(lang, K::RoomFileSharing),
                        &[("n", active_uploads.to_string())],
                    ))
                    .size(10)
                    .color(color(tokens.text_muted)),
                );
            }
            sender_row = sender_row.push(iced::widget::Space::new().width(Length::Fill));
            sender_row = sender_row.push(
                button(text(i18n::t(lang, K::RoomFileWithdraw)).size(10))
                    .padding([size::S1, size::S2])
                    .on_press(Message::FileWithdraw(offer.file_id))
                    .style(move |_, status| style::outlined(tokens, status)),
            );
            body = body.push(sender_row);
        }
        FileCardAction::Download => {
            body = body.push(
                button(text(i18n::t(lang, K::RoomFileDownload)).size(11))
                    .padding([size::S1, size::S2])
                    .on_press(Message::FileDownload(offer.file_id))
                    .style(move |_, status| style::outlined(tokens, status)),
            );
        }
        FileCardAction::Downloading { progress } => {
            let percent = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;
            body = body
                .push(iced::widget::progress_bar(0.0..=1.0, progress).girth(Length::Fixed(6.0)));
            body = body.push(
                row![
                    text(i18n::fill(
                        i18n::t(lang, K::RoomFileProgress),
                        &[("pct", percent.to_string())],
                    ))
                    .size(10),
                    iced::widget::Space::new().width(Length::Fill),
                    button(text(i18n::t(lang, K::RoomFileCancel)).size(10))
                        .padding([size::S1, size::S2])
                        .on_press(Message::FileCancel(offer.file_id))
                        .style(move |_, status| style::outlined(tokens, status)),
                ]
                .spacing(size::S1)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            );
        }
        FileCardAction::Completed { saved_path } => {
            body = body.push(
                row![
                    text(i18n::t(lang, K::RoomFileSaved))
                        .size(10)
                        .color(color(tokens.text_muted)),
                    iced::widget::Space::new().width(Length::Fill),
                    button(text(i18n::t(lang, K::RoomFileShowInFolder)).size(10))
                        .padding([size::S1, size::S2])
                        .on_press(Message::FileShowInFolder(saved_path))
                        .style(move |_, status| style::outlined(tokens, status)),
                ]
                .spacing(size::S1)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            );
        }
        FileCardAction::Failed { reason } => {
            body = body.push(
                text(i18n::t(lang, K::RoomFileFailed))
                    .size(10)
                    .color(color(tokens.danger)),
            );
            // The label above is localised; this detail is whatever produced
            // it - a localised sentence for every wire abort reason (all ten
            // are mapped, and the catalog stores them resolved) or for a
            // digest mismatch (mapped from the core enum). Only the worker's
            // free-form I/O text stays raw English. Drawn as its own line,
            // never concatenated into the label.
            body = body.push(
                text(one_line(&reason))
                    .size(10)
                    .color(color(tokens.text_muted)),
            );
        }
        FileCardAction::Settled { status } => {
            body = body.push(
                text(i18n::t(lang, status))
                    .size(10)
                    .color(color(tokens.text_muted)),
            );
        }
    }
    container(body)
        .padding(size::S1)
        .width(Length::Fill)
        .style(move |_| style::inset(tokens))
        .into()
}

/// What a file card's status area shows: the offer's status with the
/// own-offer side folded in. Pure, so every branch is testable without a
/// window.
#[derive(Clone, Debug, PartialEq)]
enum FileCardAction {
    /// This client's own offer, still up: the sharing badge (with the number
    /// of live uploads of it) and Withdraw.
    Sharing { active_uploads: usize },
    /// A peer's available offer: Download.
    Download,
    /// A running download: the progress bar, its percentage and Cancel.
    Downloading { progress: f32 },
    /// A saved download: the Saved badge and Show in folder.
    Completed { saved_path: PathBuf },
    /// A failed transfer: the localised label plus the reason detail.
    Failed { reason: String },
    /// A settled offer: one muted status word.
    Settled { status: K },
}

/// Map an offer and its side to a card action.
///
/// The status comes first, as the web card orders it: an own offer only shows
/// the sharing badge and Withdraw while it is [`OfferStatus::Available`];
/// once withdrawn (or when its sender left) it is a muted status and Withdraw
/// is gone, so a press can never re-send a withdraw for a removed offer. The
/// two running states cannot belong to an own offer (a pull of one's own file
/// is refused) and are mapped as the receiver's for completeness.
fn file_card_action(offer: &FileOffer, mine: bool, active_uploads: usize) -> FileCardAction {
    match &offer.status {
        OfferStatus::Available if mine => FileCardAction::Sharing { active_uploads },
        OfferStatus::Available => FileCardAction::Download,
        OfferStatus::Downloading { progress } => FileCardAction::Downloading {
            progress: *progress,
        },
        OfferStatus::Completed { saved_path } => FileCardAction::Completed {
            saved_path: saved_path.clone(),
        },
        OfferStatus::Failed { reason } => FileCardAction::Failed {
            reason: reason.clone(),
        },
        OfferStatus::SenderLeft => FileCardAction::Settled {
            status: K::RoomFileSenderLeft,
        },
        OfferStatus::Withdrawn => FileCardAction::Settled {
            status: K::RoomFileWithdrawn,
        },
    }
}

/// One chat line: the sender's name (small, muted) over the message body. The
/// body is drawn as text and never as markup — remote input is not a document.
fn chat_line_row<'a>(
    tokens: Tokens,
    line: &'a openroom_proto::ws::ChatLine,
) -> Element<'a, Message> {
    column![
        text(one_line(&line.sender_name))
            .size(11)
            .color(color(tokens.text_muted)),
        text(&line.text).size(13),
    ]
    .spacing(size::S1)
    .width(Length::Fill)
    .into()
}

/// The action a share-status sentence offers, from this client's own share
/// reply. A failure (or a closed window/tab) is dismissible there; a paused
/// tab share offers Return to shared tab; a live share's sentence is a
/// status, and its one action is the dock's share control to its right (the
/// single stop). A stop button on the sentence too is the duplicate pair the
/// operator saw. Pure so the rule is a value a test can pin.
fn share_status_action(screen: Option<&crate::media::ScreenReply>) -> Option<(K, Message)> {
    match screen {
        // A paused tab share is still live, and its sentence offers the way
        // back to the shared tab rather than a duplicate stop.
        Some(reply) if reply.tab_paused => {
            Some((K::RoomShareReturnToTab, Message::ReturnToSharedTab))
        }
        // A failure, a closed window and a closed tab all leave a sentence
        // that will not clear on its own, so all offer Dismiss. A live
        // share's sentence is a status, and its one action is the dock's
        // share control to its right.
        Some(reply) if reply.error.is_some() || reply.target_closed || reply.tab_closed => {
            Some((K::CommonDismiss, Message::DismissShareError))
        }
        _ => None,
    }
}

/// The dock's system-audio cue label, and whether it reads muted, from the
/// media thread's last reply: the failure's own sentence when one failed, "on"
/// while the capture is mixed into the outbound audio, and "off" otherwise. The
/// sentence is folded to its first line so the one-row cue cannot grow.
fn share_audio_cue_label(
    lang: Lang,
    reply: Option<&crate::media::ShareAudioReply>,
) -> (String, bool) {
    let Some(reply) = reply else {
        return (i18n::t(lang, K::RoomShareSystemAudioOff).to_string(), false);
    };
    if let Some(error) = reply.error.as_deref() {
        let sentence = error
            .split(['\r', '\n'])
            .next()
            .unwrap_or_default()
            .to_string();
        return (sentence, true);
    }
    let key = if reply.active {
        K::RoomShareSystemAudioOn
    } else {
        K::RoomShareSystemAudioOff
    };
    (i18n::t(lang, key).to_string(), false)
}

/// One line of share feedback: the sentence, and the direct action that
/// resolves it. The action is a small outlined button when there is one (stop
/// a live share, dismiss a failure) and nothing otherwise. It is a single row,
/// so a reason is folded to its first line before it is handed here.
fn dock_status_line<'a>(
    tokens: Tokens,
    lang: Lang,
    sentence: String,
    action: Option<(K, Message)>,
    danger: bool,
) -> Element<'a, Message> {
    let mut line = row![text(sentence).size(12).color(color(if danger {
        tokens.danger
    } else {
        // The dock is glass now and follows the mode, so its sentence is the
        // same ink the rest of the bar uses - no separate dock constant.
        tokens.text
    }))]
    .spacing(size::S2)
    .align_y(Alignment::Center);
    if let Some((label, message)) = action {
        line = line.push(
            button(text(i18n::t(lang, label)).size(11))
                .padding([size::S1, size::S2])
                .on_press(message)
                .style(move |_, status| style::outlined(tokens, status)),
        );
    }
    line.into()
}

/// The always-open target picker: a panel over the meeting listing the screens,
/// browser tabs and windows a share can capture, with Refresh and Cancel. It is drawn while
/// `app.share_picker_open`, so pressing Share always offers a choice — a laptop
/// with one monitor gets the picker, never a silent auto-start. Selecting a row
/// starts that exact target.
///
/// The panel is an opaque card over the body: the room stays visible around it,
/// which is what makes "overlay" honest rather than a second screen. The list is
/// scrollable at a fixed height so a host with many windows scrolls inside the
/// panel rather than growing it off the window.
fn share_picker<'a>(
    tokens: Tokens,
    lang: Lang,
    share_audio_enabled: bool,
    // Whether the media thread reported a capture backend this build can use,
    // from its own reply rather than a build-wide global, so a fixture with no
    // thread can drive the enabled and unavailable branches.
    audio_available: bool,
    targets: &'a [(CaptureTarget, TargetLabel)],
    tabs: &'a [BrowserTabInfo],
    tabs_loading: bool,
) -> Element<'a, Message> {
    let header = row![
        text(i18n::t(lang, K::RoomSharePickerTitle)).size(14),
        iced::widget::Space::new().width(Length::Fill),
        container(
            button(text(i18n::t(lang, K::RoomSharePickerRefresh)).size(12))
                .padding([size::S1, size::S2])
                .on_press(Message::RefreshShareTargets)
                .style(move |_, status| style::outlined(tokens, status)),
        )
        .id(share_picker_refresh_id()),
        container(
            button(text(i18n::t(lang, K::RoomSharePickerCancel)).size(12))
                .padding([size::S1, size::S2])
                .on_press(Message::CloseSharePicker)
                .style(move |_, status| style::outlined(tokens, status)),
        )
        .id(share_picker_cancel_id()),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let mut list = column![].spacing(size::S1).width(Length::Fill);
    list = list.push(
        text(i18n::t(lang, K::RoomSharePickerScreens))
            .size(11)
            .color(color(tokens.text_muted)),
    );
    for (index, (target, label)) in targets.iter().enumerate() {
        if matches!(
            label,
            TargetLabel::Monitor { .. } | TargetLabel::WholeScreen
        ) {
            list = list.push(share_picker_row(
                index,
                target.clone(),
                target_label(lang, label),
                Vec::new(),
                tokens,
            ));
        }
    }
    // The browser-tab section, between the screens and the windows: the
    // heading and its note always draw (so the feature is discoverable even
    // with no browser open), the loading line while the scan runs, and one
    // row per tab in enumeration order. Choosing a row activates that tab
    // in its window and shares the window (see app::start_share).
    list = list.push(
        text(i18n::t(lang, K::RoomSharePickerTabs))
            .size(11)
            .color(color(tokens.text_muted)),
    );
    list = list.push(
        text(i18n::t(lang, K::RoomSharePickerTabsNote))
            .size(11)
            .color(color(tokens.text_muted)),
    );
    if tabs_loading {
        list = list.push(
            text(i18n::t(lang, K::RoomSharePickerTabsLoading))
                .size(11)
                .color(color(tokens.text_muted)),
        );
    }
    for (tab_index, tab) in tabs.iter().enumerate() {
        let target = CaptureTarget::BrowserTab {
            hwnd: tab.hwnd,
            browser_name: tab.browser_name.clone(),
            window_title: tab.window_title.clone(),
            tab_title: tab.tab_title.clone(),
            tab_index: tab.tab_index,
            runtime_id: tab.runtime_id.clone(),
        };
        let pills: Vec<String> = if tab.is_active {
            vec![i18n::t(lang, K::RoomSharePickerTabActive).to_string()]
        } else {
            Vec::new()
        };
        list = list.push(share_picker_tab_row(
            tab_index,
            target,
            format!("[{}] {}", tab.browser_name, window_title(&tab.tab_title)),
            pills,
            tokens,
        ));
    }
    list = list.push(
        text(i18n::t(lang, K::RoomSharePickerWindows))
            .size(11)
            .color(color(tokens.text_muted)),
    );
    let mut windows = 0usize;
    for (index, (target, label)) in targets.iter().enumerate() {
        if let TargetLabel::Window {
            process_name,
            minimized,
            ..
        } = label
        {
            windows += 1;
            let mut pills = Vec::new();
            if !process_name.is_empty() {
                pills.push(process_name.clone());
            }
            if *minimized {
                pills.push(i18n::t(lang, K::RoomSharePickerMinimized).to_string());
            }
            list = list.push(share_picker_row(
                index,
                target.clone(),
                target_label(lang, label),
                pills,
                tokens,
            ));
        }
    }
    if windows == 0 {
        list = list.push(
            text(i18n::t(lang, K::RoomSharePickerNoWindows))
                .size(11)
                .color(color(tokens.text_muted)),
        );
    }

    // The system-audio preference for the share about to start. A preference
    // only: the dock's cue, from the thread's reply, is what says whether the
    // capture is actually mixed in. A build that cannot capture system audio
    // draws the checkbox disabled, with a localized notice, rather than offering
    // a control nothing can back.
    let mut audio_check = checkbox(share_audio_enabled)
        .label(i18n::t(lang, K::RoomShareSystemAudio))
        .style(move |_, status| style::toggle(tokens, status));
    if audio_available {
        audio_check = audio_check.on_toggle(Message::SetShareAudio);
    }
    let mut audio = column![].spacing(size::S1).width(Length::Fill);
    audio = audio.push(container(audio_check).id(share_picker_audio_id()));
    if !audio_available {
        audio = audio.push(
            text(i18n::t(lang, K::RoomShareSystemAudioUnavailable))
                .size(11)
                .color(color(tokens.text_muted)),
        );
    }

    let panel = container(
        column![
            header,
            audio,
            scrollable(list)
                .height(Length::Fixed(320.0))
                .width(Length::Fill),
        ]
        .spacing(size::S2)
        .width(Length::Fill),
    )
    .width(Length::Fixed(460.0))
    .padding(size::S4)
    .style(move |_| style::inset(tokens))
    .id(share_picker_id());

    container(panel)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
}

/// One picker row: a full-width, left-aligned button that starts a share on the
/// target it names, with any badge pills (a window's process name, a
/// minimized tag, a tab's active tag) trailing the label. The container
/// carries the row's Id (iced buttons have none) so a test can read the
/// row's real rectangle and click it.
fn share_picker_row<'a>(
    index: usize,
    target: CaptureTarget,
    label: String,
    pills: Vec<String>,
    tokens: Tokens,
) -> Element<'a, Message> {
    share_picker_row_with_id(share_picker_row_id(index), target, label, pills, tokens)
}

/// One browser-tab picker row, keyed in the tab list's own index space (see
/// share_picker_tab_row_id) because a tab is not a share_targets row.
fn share_picker_tab_row<'a>(
    index: usize,
    target: CaptureTarget,
    label: String,
    pills: Vec<String>,
    tokens: Tokens,
) -> Element<'a, Message> {
    share_picker_row_with_id(share_picker_tab_row_id(index), target, label, pills, tokens)
}

fn share_picker_row_with_id<'a>(
    id: iced::widget::Id,
    target: CaptureTarget,
    label: String,
    pills: Vec<String>,
    tokens: Tokens,
) -> Element<'a, Message> {
    let mut line = row![
        text(label)
            .size(13)
            .width(Length::Fill)
            .align_x(Alignment::Start)
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center);
    for pill in pills {
        line = line.push(picker_pill(tokens, pill));
    }
    container(
        button(line)
            .width(Length::Fill)
            .padding([size::S1, size::S2])
            .on_press(Message::StartShare(target))
            .style(move |_, status| style::outlined(tokens, status)),
    )
    .width(Length::Fill)
    .id(id)
    .into()
}

/// A small tag trailing a picker row's label: muted ink on the inset card,
/// so a process name or a state word reads as a badge on the row rather
/// than as part of the window's title.
fn picker_pill<'a>(tokens: Tokens, label: String) -> Element<'a, Message> {
    container(text(label).size(10).color(color(tokens.text_muted)))
        .padding([size::S1, size::S2])
        .style(move |_| style::inset(tokens))
        .into()
}

/// The `widget::Id` of the dock bar. A test measures the whole control strip so
/// a control that overflows the window or the dock fails there rather than by
/// eye.
/// The `widget::Id` of the whiteboard sheet, so a UI test can find it.
pub(crate) fn whiteboard_sheet_id() -> iced::widget::Id {
    iced::widget::Id::from("whiteboard-sheet")
}

/// The `widget::Id` of the whiteboard's inline text field: the app focuses
/// it by this id the moment the Text tool opens an edit, so typing (IME
/// included) goes straight into the field.
pub(crate) fn wb_text_input_id() -> iced::widget::Id {
    iced::widget::Id::from("whiteboard-text-input")
}

/// The `widget::Id` of the pen's inline text field (focused when the text tool
/// opens the editor).
pub(crate) fn pen_text_input_id() -> iced::widget::Id {
    iced::widget::Id::from("pen-text-input")
}

/// The `widget::Id` of the annotation viewer's inline text field (focused
/// when the Text tool opens an edit on the Stage canvas).
pub(crate) fn ann_text_input_id() -> iced::widget::Id {
    iced::widget::Id::from("annotation-text-input")
}

/// The `widget::Id` of one whiteboard toolbar control by name (`undo`,
/// `redo`, `clear-mine`, `clear-page`, `export`, `allow-draw`, `close`,
/// `add-page`), so a UI test presses it by name rather than by position.
pub(crate) fn whiteboard_id(name: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("whiteboard-{name}"))
}

/// The `widget::Id` of one filmstrip page thumb (0-based page).
pub(crate) fn whiteboard_page_id(page: u8) -> iced::widget::Id {
    iced::widget::Id::from(format!("whiteboard-page-{page}"))
}

/// The `widget::Id` of one whiteboard toolbar tool button.
pub(crate) fn whiteboard_tool_id(tool: PenTool) -> iced::widget::Id {
    whiteboard_id(&format!("tool-{}", tool.name()))
}

/// The `widget::Id` of one whiteboard toolbar colour swatch (pen palette order).
pub(crate) fn whiteboard_color_id(index: usize) -> iced::widget::Id {
    whiteboard_id(&format!("color-{index}"))
}

/// The `widget::Id` of one whiteboard toolbar width preset (`S`, `M`, `L`).
pub(crate) fn whiteboard_size_id(label: &str) -> iced::widget::Id {
    whiteboard_id(&format!("size-{}", label.to_ascii_lowercase()))
}

pub(crate) fn dock_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-dock")
}

/// The `widget::Id` of one dock control (`mic`, `cam`, `share`, `leave`), so a
/// test can read each control's real rectangle and prove the strip stays in
/// bounds with no overlapping buttons at the shipped window size.
pub(crate) fn dock_control_id(name: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-dock-{name}"))
}

/// The `widget::Id` of the dock's share status line.
pub(crate) fn dock_status_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-dock-status")
}

/// The `widget::Id` of the dock's system-audio cue, so a test can prove it is
/// drawn while a share is live and that a press toggles the preference.
pub(crate) fn dock_share_audio_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-dock-share-audio")
}

/// The breakout manager panel, for the headless layout tests.
pub(crate) fn breakout_panel_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-breakout-panel")
}

/// The `widget::Id` of the in-meeting side drawer, so a test can measure the
/// panel and prove it sits inside the window beside the stage rather than over
/// it.
pub(crate) fn panel_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-panel")
}

/// The `widget::Id` of the segmented pill that holds both drawer tabs, so a
/// test can prove it hugs its two content-sized tabs instead of being stretched
/// by the header's fill spacer.
pub(crate) fn panel_tabs_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-panel-tabs")
}

/// The `widget::Id` of one drawer tab (`people`, `chat`), so a test can press a
/// tab by its own rectangle.
pub(crate) fn panel_tab_id(name: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-panel-tab-{name}"))
}

/// The `widget::Id` of a drawer tab's count badge, so a test can prove the
/// badge has a non-collapsed box and the tab's width matches its content.
pub(crate) fn panel_tab_badge_id(name: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-panel-tab-badge-{name}"))
}

/// The `widget::Id` of the header's lock/unlock control, so a test can prove a
/// moderator is offered it and a guest is not.
pub(crate) fn host_lock_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-host-lock")
}

/// The `widget::Id` of the room-lock badge every participant sees, so a test
/// can prove a guest is shown that the room is locked.
pub(crate) fn room_lock_badge_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-room-lock-badge")
}

/// The `widget::Id` of the meeting's moderation-refusal line, so a test can
/// prove a refused action is shown rather than swallowed.
pub(crate) fn moderation_notice_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-moderation-notice")
}

/// The `widget::Id` of that line's Dismiss control.
pub(crate) fn moderation_dismiss_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-moderation-dismiss")
}

/// The `widget::Id` of the header's share-policy control.
pub(crate) fn host_share_policy_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-host-share-policy")
}

/// The `widget::Id` of the header's stop-presenter control.
pub(crate) fn host_stop_presenter_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-host-stop-presenter")
}

/// The `widget::Id` of one roster action, keyed by `<participant>-<action>`
/// (`bob-mic`, `bob-remove`, `bob-host`, `bob-cohost`), so a test can press
/// the exact action it draws for a peer.
pub(crate) fn roster_action_id(suffix: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-roster-action-{suffix}"))
}

/// The `widget::Id` of the removal confirmation's confirm control.
pub(crate) fn remove_confirm_id(participant: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-remove-confirm-{participant}"))
}

/// The `widget::Id` of the removal confirmation's cancel control.
pub(crate) fn remove_cancel_id(participant: &str) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-remove-cancel-{participant}"))
}

/// The `widget::Id` of the chat composer's text input, so a test can type into
/// it and prove the text reaches the model.
pub(crate) fn chat_input_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-chat-input")
}

/// The `widget::Id` of the always-open share picker panel.
pub(crate) fn share_picker_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-share-picker")
}

/// The `widget::Id` of one picker row, by its index in the target list, so a
/// test can click the exact row it draws.
pub(crate) fn share_picker_row_id(index: usize) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-share-picker-row-{index}"))
}

/// The widget::Id of one browser-tab picker row, by its index in the
/// enumerated tab list, so a test can click the exact tab row it draws.
pub(crate) fn share_picker_tab_row_id(index: usize) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-share-picker-tab-row-{index}"))
}

/// The `widget::Id` of the picker's Refresh action.
pub(crate) fn share_picker_refresh_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-share-picker-refresh")
}

/// The `widget::Id` of the picker's Cancel action.
pub(crate) fn share_picker_cancel_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-share-picker-cancel")
}

/// The `widget::Id` of the picker's system-audio checkbox, so a test can prove
/// the preference is offered and that a press sets it.
pub(crate) fn share_picker_audio_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-share-picker-audio")
}

/// The `widget::Id` of the header's settings control.
pub(crate) fn settings_button_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-settings-button")
}

/// The `widget::Id` of the header's network-quality chip (W2-L16).
pub(crate) fn net_chip_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-net-chip")
}

/// The `widget::Id` of the failed-reconnect banner's Retry (W2-L16).
pub(crate) fn net_retry_button_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-net-retry")
}

/// The `widget::Id` of the failed-reconnect banner row (W2-L16).
pub(crate) fn net_failed_banner_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-net-failed")
}

/// The `widget::Id` of the header's device control.
pub(crate) fn devices_button_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-devices-button")
}

/// The `widget::Id` of the device modal panel.
pub(crate) fn device_picker_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-device-picker")
}

/// The `widget::Id` of the device modal's Refresh action.
pub(crate) fn device_picker_refresh_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-device-picker-refresh")
}

/// The `widget::Id` of the device modal's Close action.
pub(crate) fn device_picker_cancel_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-device-picker-cancel")
}

/// The `widget::Id` of one device row: `slot` is `0` for the always-first
/// "System default" row and `index + 1` for a listed device.
pub(crate) fn device_picker_row_id(kind: DeviceKind, slot: usize) -> iced::widget::Id {
    iced::widget::Id::from(format!("meeting-device-picker-{}-{slot}", kind.key()))
}

/// How far above the window's bottom edge the quick device popover floats: the
/// dock's height plus a margin, so it is anchored above the mic/cam carets that
/// open it rather than covering them.
const QUICK_POPOVER_CLEARANCE: f32 = 96.0;

/// The device popover: three sections — microphones, speakers, cameras — each
/// with a "System default" row first and the machine's devices under it, the
/// active one marked, and a one-line fallback notice when a switch landed
/// elsewhere. The prototype's 310 px `.device-popover`, anchored above the
/// dock's device carets.
pub(crate) fn device_picker<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let header = row![
        text(i18n::t(lang, K::RoomDevicesTitle)).size(13),
        iced::widget::Space::new().width(Length::Fill),
        container(tip(
            button(control_icon(Icon::Refresh, color(tokens.text), 13.0, 0.0))
                .padding(size::S1)
                .on_press(Message::RefreshDevices)
                .style(move |_, status| style::quiet(tokens, status)),
            i18n::t(lang, K::RoomSharePickerRefresh),
            tooltip::Position::Bottom,
        ))
        .id(device_picker_refresh_id()),
        container(tip(
            button(control_icon(Icon::Close, color(tokens.text), 13.0, 0.0))
                .padding(size::S1)
                .on_press(Message::CloseDevices)
                .style(move |_, status| style::quiet(tokens, status)),
            i18n::t(lang, K::CommonClose),
            tooltip::Position::Bottom,
        ))
        .id(device_picker_cancel_id()),
    ]
    .spacing(size::S1)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let mut list = column![].spacing(size::S1).width(Length::Fill);
    if let Some((kind, reason)) = app.device_notice {
        list = list.push(
            text(device_notice_text(lang, kind, reason))
                .size(11)
                .color(color(tokens.danger)),
        );
    }
    list = list.push(device_section(
        tokens,
        lang,
        K::RoomDevicesMics,
        &app.devices.mics,
        DeviceKind::Mic,
        &app.mic_device,
    ));
    list = list.push(device_section(
        tokens,
        lang,
        K::RoomDevicesSpeakers,
        &app.devices.speakers,
        DeviceKind::Speaker,
        &app.speaker_device,
    ));
    list = list.push(device_section(
        tokens,
        lang,
        K::RoomDevicesCameras,
        &app.devices.cameras,
        DeviceKind::Camera,
        &app.camera_device,
    ));

    let panel = container(
        column![
            header,
            scrollable(list)
                .height(Length::Fixed(320.0))
                .width(Length::Fill),
        ]
        .spacing(size::S2)
        .width(Length::Fill),
    )
    .width(Length::Fixed(310.0))
    .padding(size::S3)
    .style(move |_| style::quick_popover(tokens))
    .id(device_picker_id());

    // Anchored above the dock's device carets, not centred: the popover is a
    // extension of the control that opens it.
    container(panel)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(iced::Padding {
            top: 0.0,
            right: size::S4,
            bottom: QUICK_POPOVER_CLEARANCE,
            left: size::S4,
        })
        .align_x(iced::alignment::Horizontal::Center)
        .align_y(iced::alignment::Vertical::Bottom)
        .into()
}

/// One device section: its heading, the always-first OS-default row, and the
/// listed devices (or a "None found" line when the backend returned none).
fn device_section<'a>(
    tokens: Tokens,
    lang: Lang,
    heading: K,
    list: &'a [DeviceInfo],
    kind: DeviceKind,
    current: &DeviceSelection,
) -> Element<'a, Message> {
    let mut col = column![
        text(i18n::t(lang, heading))
            .size(11)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S1)
    .width(Length::Fill);
    col = col.push(device_row(
        tokens,
        i18n::t(lang, K::RoomDevicesDefault).to_string(),
        kind,
        0,
        DeviceSelection::Default,
        current.is_default(),
    ));
    for (index, dev) in list.iter().enumerate() {
        col = col.push(device_row(
            tokens,
            dev.label.clone(),
            kind,
            index + 1,
            DeviceSelection::Specific(dev.id.clone()),
            current.id() == Some(dev.id.as_str()),
        ));
    }
    if list.is_empty() {
        col = col.push(
            text(i18n::t(lang, K::RoomDevicesNone))
                .size(11)
                .color(color(tokens.text_muted)),
        );
    }
    col.into()
}

/// One device row: a full-width, left-aligned button that switches to the device
/// it names. The active row carries a check mark so the modal says which device
/// is in use. The `container` carries the row's `Id` (iced buttons have none) so
/// a test can read the row's rectangle and click it.
fn device_row<'a>(
    tokens: Tokens,
    label: String,
    kind: DeviceKind,
    slot: usize,
    sel: DeviceSelection,
    active: bool,
) -> Element<'a, Message> {
    let label = if active {
        format!("✓ {label}")
    } else {
        label
    };
    container(
        button(
            text(label)
                .size(13)
                .width(Length::Fill)
                .align_x(Alignment::Start),
        )
        .width(Length::Fill)
        .padding([size::S1, size::S2])
        .on_press(device_message(kind, sel))
        .style(move |_, status| style::outlined(tokens, status)),
    )
    .width(Length::Fill)
    .id(device_picker_row_id(kind, slot))
    .into()
}

/// The message one device row sends, from the section it lives in.
fn device_message(kind: DeviceKind, sel: DeviceSelection) -> Message {
    match kind {
        DeviceKind::Mic => Message::PickMic(sel),
        DeviceKind::Speaker => Message::PickSpeaker(sel),
        DeviceKind::Camera => Message::PickCamera(sel),
    }
}

/// The one-line fallback: which kind fell back and why, filled into
/// `room.devicesNotice`.
fn device_notice_text(lang: Lang, kind: DeviceKind, reason: FallbackReason) -> String {
    let kind_label = match kind {
        DeviceKind::Mic => i18n::t(lang, K::RoomDevicesMics),
        DeviceKind::Speaker => i18n::t(lang, K::RoomDevicesSpeakers),
        DeviceKind::Camera => i18n::t(lang, K::RoomDevicesCameras),
    };
    let reason_label = match reason {
        FallbackReason::Lost => i18n::t(lang, K::RoomDevicesReasonLost),
        FallbackReason::OpenFailed => i18n::t(lang, K::RoomDevicesReasonFailed),
        FallbackReason::NoDevices => i18n::t(lang, K::RoomDevicesReasonNone),
    };
    i18n::fill(
        i18n::t(lang, K::RoomDevicesNotice),
        &[
            ("kind", kind_label.to_string()),
            ("reason", reason_label.to_string()),
        ],
    )
}

// -- breakout rooms ----------------------------------------------------------

/// A small segmented-style control shared by the breakout manager and HUD.
/// `press` is `None` for a disabled control, matching how the dock omits
/// `on_press` rather than styling a live button as dead.
fn breakout_small_button<'a>(
    tokens: Tokens,
    label: String,
    press: Option<Message>,
    active: bool,
) -> Element<'a, Message> {
    let mut control = button(text(label).size(11))
        .padding([size::S1, size::S2])
        // A chosen chip is the semantic indigo selected face (never red); the
        // rest are the chrome face.
        .style(move |_, status| {
            if active {
                style::selected(tokens, status)
            } else {
                style::outlined(tokens, status)
            }
        });
    if let Some(message) = press {
        control = control.on_press(message);
    }
    control.into()
}

/// The manager's primary action: the lacquer CTA (the prototype's `.cta-btn`).
fn breakout_cta<'a>(tokens: Tokens, label: String, press: Message) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([size::S1, size::S3])
        .on_press(press)
        .style(move |_, status| style::filled(tokens, status))
        .into()
}

/// A muted section heading inside the manager.
fn breakout_section<'a>(tokens: Tokens, lang: Lang, key: K) -> Element<'a, Message> {
    text(i18n::t(lang, key))
        .size(11)
        .color(color(tokens.text_muted))
        .into()
}

/// "Main room" or "Room k", the one label every assignment control reuses.
fn breakout_room_label(lang: Lang, index: u8) -> String {
    if index == 0 {
        i18n::t(lang, K::BreakoutUnassigned).to_string()
    } else {
        i18n::fill(
            i18n::t(lang, K::BreakoutRoomShort),
            &[("k", index.to_string())],
        )
    }
}

/// One person with a disclosure that opens the room choices. `moving` picks
/// the live-session action (Move) over the setup one (Assign); both are host
/// calls on the same root room.
#[allow(clippy::too_many_arguments)] // one value per control the row exposes
fn breakout_disclosure_row<'a>(
    tokens: Tokens,
    lang: Lang,
    participant_id: &str,
    label: &str,
    current: u8,
    rooms: u8,
    open: bool,
    moving: bool,
) -> Element<'a, Message> {
    let id = participant_id.to_string();
    let mut body = column![].spacing(size::S1);
    body = body.push(
        row![
            text(label.to_string()).size(11),
            iced::widget::Space::new().width(Length::Fill),
            breakout_small_button(
                tokens,
                breakout_room_label(lang, current),
                Some(Message::Breakout(BreakoutMsg::AssignOpen(id.clone()))),
                open,
            ),
        ]
        .spacing(size::S2)
        .align_y(Alignment::Center),
    );
    if open {
        let mut choices = row![].spacing(size::S1);
        for room in 0..=rooms {
            let pick = if moving {
                Message::Breakout(BreakoutMsg::MoveParticipant(id.clone(), room))
            } else {
                Message::Breakout(BreakoutMsg::Assign(id.clone(), room))
            };
            choices = choices.push(breakout_small_button(
                tokens,
                breakout_room_label(lang, room),
                Some(pick),
                room == current,
            ));
        }
        body = body.push(choices);
    }
    body.into()
}

/// The host's setup form, drawn while no session is active.
fn breakout_setup_body<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let setup = &app.breakout.setup;
    let mut body = column![].spacing(size::S2).width(Length::Fill);

    body = body.push(breakout_section(tokens, lang, K::BreakoutRooms));
    body = body.push(
        row![
            breakout_small_button(
                tokens,
                i18n::t(lang, K::BreakoutFewer).to_string(),
                Some(Message::Breakout(BreakoutMsg::RoomsDelta(-1))),
                false,
            ),
            text(setup.rooms.to_string()).size(13),
            breakout_small_button(
                tokens,
                i18n::t(lang, K::BreakoutMore).to_string(),
                Some(Message::Breakout(BreakoutMsg::RoomsDelta(1))),
                false,
            ),
        ]
        .spacing(size::S2)
        .align_y(Alignment::Center),
    );

    body = body.push(breakout_section(tokens, lang, K::BreakoutMode));
    let mut modes = row![].spacing(size::S1);
    for (mode, key) in [
        (AssignmentMode::Auto, K::BreakoutModeAuto),
        (AssignmentMode::Manual, K::BreakoutModeManual),
        (AssignmentMode::SelfSelect, K::BreakoutModeSelf),
    ] {
        modes = modes.push(breakout_small_button(
            tokens,
            i18n::t(lang, key).to_string(),
            Some(Message::Breakout(BreakoutMsg::SetMode(mode))),
            setup.mode == mode,
        ));
    }
    body = body.push(modes);

    body = body.push(breakout_section(tokens, lang, K::BreakoutDuration));
    let mut durations = row![].spacing(size::S1).align_y(Alignment::Center);
    for minutes in [5u32, 10, 15, 30] {
        let secs = minutes * 60;
        durations = durations.push(breakout_small_button(
            tokens,
            i18n::fill(
                i18n::t(lang, K::BreakoutMinutes),
                &[("n", minutes.to_string())],
            ),
            Some(Message::Breakout(BreakoutMsg::SetDuration(secs))),
            setup.duration_secs == secs,
        ));
    }
    durations = durations.push(
        text_input(
            i18n::t(lang, K::BreakoutCustomMinutes),
            &setup.custom_minutes,
        )
        .width(Length::Fixed(130.0))
        .padding([size::S1, size::S2])
        .on_input(|value| Message::Breakout(BreakoutMsg::CustomMinutes(value)))
        .on_submit(Message::Breakout(BreakoutMsg::CustomMinutesSubmit))
        .style(move |_, status| style::field(tokens, status)),
    );
    durations = durations.push(breakout_small_button(
        tokens,
        i18n::t(lang, K::BreakoutSetDuration).to_string(),
        Some(Message::Breakout(BreakoutMsg::CustomMinutesSubmit)),
        false,
    ));
    body = body.push(durations);

    body = body.push(breakout_section(tokens, lang, K::BreakoutCountdown));
    let mut countdowns = row![].spacing(size::S1);
    for secs in [15u16, 30, 60] {
        countdowns = countdowns.push(breakout_small_button(
            tokens,
            i18n::fill(
                i18n::t(lang, K::BreakoutSeconds),
                &[("n", secs.to_string())],
            ),
            Some(Message::Breakout(BreakoutMsg::SetCountdown(secs))),
            setup.countdown_secs == secs,
        ));
    }
    body = body.push(countdowns);

    for k in 1..=setup.rooms {
        body = body.push(
            row![
                text(i18n::fill(
                    i18n::t(lang, K::BreakoutRoomTitle),
                    &[("k", k.to_string())],
                ))
                .size(11)
                .width(Length::Fixed(120.0)),
                text_input("", setup.title(k))
                    .width(Length::Fill)
                    .padding([size::S1, size::S2])
                    .on_input(move |value| Message::Breakout(BreakoutMsg::TitleInput(k, value)))
                    .style(move |_, status| style::field(tokens, status)),
            ]
            .spacing(size::S2)
            .align_y(Alignment::Center),
        );
    }

    if setup.mode == AssignmentMode::Manual {
        body = body.push(breakout_section(tokens, lang, K::BreakoutAssignments));
        for entry in &app.roster {
            body = body.push(breakout_disclosure_row(
                tokens,
                lang,
                &entry.participant_id,
                &entry.name,
                setup.assignment(&entry.participant_id),
                setup.rooms,
                app.breakout.move_open.as_deref() == Some(entry.participant_id.as_str()),
                false,
            ));
        }
    }

    body = body.push(breakout_cta(
        tokens,
        i18n::t(lang, K::BreakoutOpen).to_string(),
        Message::Breakout(BreakoutMsg::OpenSession),
    ));
    body.into()
}

/// The host's live-session view: per-room rosters, Move disclosures, the
/// broadcast composer and the session-wide controls.
fn breakout_active_body<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Element<'a, Message> {
    let ui = &app.breakout;
    let now = crate::app::reaction_now_ms();
    let remaining = ui.remaining_secs(now);
    let rooms = ui.tree.rooms.len().min(usize::from(u8::MAX)) as u8;
    let mut body = column![].spacing(size::S2).width(Length::Fill);

    body = body.push(
        text(i18n::fill(
            i18n::t(lang, K::BreakoutSessionInfo),
            &[
                ("n", ui.tree.rooms.len().to_string()),
                ("time", format_mmss(remaining)),
            ],
        ))
        .size(11)
        .color(color(tokens.text_muted)),
    );

    for room in &ui.tree.rooms {
        let members = ui
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.rooms.iter().find(|view| view.index == room.index));
        let mut card = column![
            row![
                text(room.title.as_str()).size(13),
                text(breakout_room_label(lang, room.index))
                    .size(10)
                    .color(color(tokens.text_muted)),
                iced::widget::Space::new().width(Length::Fill),
                text(i18n::fill(
                    i18n::t(lang, K::BreakoutPeopleCount),
                    &[("n", room.member_count.to_string())],
                ))
                .size(11)
                .color(color(tokens.text_muted)),
                breakout_small_button(
                    tokens,
                    i18n::t(lang, K::BreakoutJoin).to_string(),
                    Some(Message::Breakout(BreakoutMsg::JoinRoom(room.index))),
                    false,
                ),
            ]
            .spacing(size::S2)
            .align_y(Alignment::Center),
        ]
        .spacing(size::S1);
        if let Some(view) = members {
            for member in &view.members {
                card = card.push(breakout_disclosure_row(
                    tokens,
                    lang,
                    &member.participant_id,
                    &member.name,
                    view.index,
                    rooms,
                    ui.move_open.as_deref() == Some(member.participant_id.as_str()),
                    true,
                ));
            }
        }
        body = body.push(
            container(card)
                .padding(size::S2)
                .width(Length::Fill)
                .style(move |_| style::inset(tokens)),
        );
    }

    body = body.push(
        text_input(i18n::t(lang, K::BreakoutBroadcast), &ui.announce_text)
            .padding([size::S1, size::S2])
            .on_input(|value| Message::Breakout(BreakoutMsg::AnnounceInput(value)))
            .on_submit(Message::Breakout(BreakoutMsg::SendAnnouncement))
            .style(move |_, status| style::field(tokens, status)),
    );
    body = body.push(
        row![
            breakout_small_button(
                tokens,
                i18n::t(lang, K::BreakoutSend).to_string(),
                Some(Message::Breakout(BreakoutMsg::SendAnnouncement)),
                false,
            ),
            breakout_small_button(
                tokens,
                i18n::t(lang, K::BreakoutExtend).to_string(),
                Some(Message::Breakout(BreakoutMsg::Extend)),
                false,
            ),
            // Closing every room is the row's destructive primary action: the
            // bright-red CTA, never an indistinct neutral chip.
            breakout_cta(
                tokens,
                i18n::t(lang, K::BreakoutCloseAll).to_string(),
                Message::Breakout(BreakoutMsg::CloseAll),
            ),
        ]
        .spacing(size::S1),
    );
    if ui.snapshot.is_none() {
        body = body.push(
            text(i18n::t(lang, K::BreakoutNoState))
                .size(11)
                .color(color(tokens.text_muted)),
        );
    }
    body.into()
}

/// The help requests the host has not answered yet.
fn breakout_help_alerts<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
) -> Option<Element<'a, Message>> {
    if app.breakout.help.is_empty() {
        return None;
    }
    let mut list = column![
        text(i18n::t(lang, K::BreakoutHelpTitle))
            .size(11)
            .color(color(tokens.text_muted))
    ]
    .spacing(size::S1);
    for alert in app.breakout.help.iter() {
        list = list.push(
            row![
                text(i18n::fill(
                    i18n::t(lang, K::BreakoutHelpAlert),
                    &[
                        ("k", alert.room_index.to_string()),
                        ("name", alert.requester_name.clone()),
                    ],
                ))
                .size(11),
                breakout_small_button(
                    tokens,
                    i18n::fill(
                        i18n::t(lang, K::BreakoutJoinHelp),
                        &[("k", alert.room_index.to_string())],
                    ),
                    Some(Message::Breakout(BreakoutMsg::HelpRoom(alert.room_index))),
                    false,
                ),
            ]
            .spacing(size::S2)
            .align_y(Alignment::Center),
        );
    }
    Some(list.into())
}

/// The host/member breakout manager, a modal card over the meeting. Responsive
/// so the 560 px panel clamps to `avail.width - 32` inside narrow windows and
/// stays centred.
pub(crate) fn breakout_manager<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
) -> Element<'a, Message> {
    iced::widget::Responsive::new(move |avail| {
        let width = 560.0_f32.min((avail.width - 32.0).max(0.0));
        breakout_manager_panel(tokens, lang, app, width)
    })
    .into()
}

fn breakout_manager_panel<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
    width: f32,
) -> Element<'a, Message> {
    let ui = &app.breakout;
    let header = row![
        text(i18n::t(lang, K::BreakoutTitle)).size(16),
        text(if ui.tree.active {
            i18n::t(lang, K::BreakoutActive)
        } else {
            i18n::t(lang, K::BreakoutSetup)
        })
        .size(11)
        .color(color(tokens.text_muted)),
        iced::widget::Space::new().width(Length::Fill),
        tip(
            button(control_icon(Icon::Close, color(tokens.text), 14.0, 0.0))
                .padding(size::S1)
                .on_press(Message::Breakout(BreakoutMsg::CloseManager))
                .style(move |_, status| style::quiet(tokens, status)),
            i18n::t(lang, K::CommonClose),
            tooltip::Position::Bottom,
        ),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let mut panel = column![header].spacing(size::S2).width(Length::Fill);
    if let Some(notice) = &ui.notice {
        panel = panel.push(
            row![
                text(notice.as_str()).size(11).color(color(tokens.danger)),
                breakout_small_button(
                    tokens,
                    i18n::t(lang, K::CommonDismiss).to_string(),
                    Some(Message::Breakout(BreakoutMsg::DismissNotice)),
                    false,
                ),
            ]
            .spacing(size::S2)
            .align_y(Alignment::Center),
        );
    }
    panel = panel.push(if ui.tree.active {
        breakout_active_body(tokens, lang, app)
    } else {
        breakout_setup_body(tokens, lang, app)
    });
    if let Some(alerts) = breakout_help_alerts(tokens, lang, app) {
        panel = panel.push(alerts);
    }

    let panel = container(panel)
        .width(Length::Fixed(width))
        .padding(size::S4)
        .style(move |_| style::metal_card(tokens))
        .id(breakout_panel_id());
    container(panel)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
}

/// The room-switch overlay: covers the meeting while the old room drains and
/// the target joins, so a stale control is never offered (the handlers guard
/// them as well). The prototype's 340 px `.transition-card`: the mark, the
/// sentence, and a slow indeterminate loader.
fn breakout_transition_overlay<'a>(
    tokens: Tokens,
    lang: Lang,
    app: &'a App,
) -> Element<'a, Message> {
    let ui = &app.breakout;
    let sentence = if ui.pending_fallback {
        i18n::t(lang, K::BreakoutMovingMain).to_string()
    } else {
        match ui.transition_room() {
            Some(0) => i18n::t(lang, K::BreakoutMovingMain).to_string(),
            Some(k) => i18n::fill(i18n::t(lang, K::BreakoutMoving), &[("k", k.to_string())]),
            None => i18n::t(lang, K::BreakoutReconnecting).to_string(),
        }
    };
    let phase = (crate::app::reaction_now_ms() % 2200) as f32 / 2200.0;
    let loader = canvas::Canvas::new(SlowLoader {
        ink: color(tokens.indigo),
        track: color(tokens.surface_3),
        phase,
    })
    .width(Length::Fixed(120.0))
    .height(Length::Fixed(3.0));
    let card = container(
        column![
            crate::ui::icons::svg_icon(Icon::RoomLogo, 58.0),
            text(sentence).size(16),
            text(i18n::t(lang, K::BreakoutPleaseWait))
                .size(12)
                .color(color(tokens.text_muted)),
            loader,
        ]
        .spacing(size::S2)
        .align_x(Alignment::Center),
    )
    .width(Length::Fixed(340.0))
    .padding([size::S6, size::S5])
    .style(move |_| style::metal_card(tokens));
    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
}

/// The transition card's indeterminate bar: a short segment sweeping a thin
/// track, the prototype's `.slow-loader`.
struct SlowLoader {
    ink: iced::Color,
    track: iced::Color,
    /// Where the sweep is, `0.0..=1.0`; the caller derives it from the clock.
    phase: f32,
}

impl<Message> canvas::Program<Message> for SlowLoader {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let height = bounds.height.max(1.0);
        let radius = iced::border::Radius::from(height / 2.0);
        let track = canvas::Path::rounded_rectangle(
            iced::Point::new(0.0, 0.0),
            iced::Size::new(bounds.width, height),
            radius,
        );
        frame.fill(&track, self.track);
        // The prototype's segment is 42% of the track, sliding from just off
        // the left edge to just off the right one.
        let segment = bounds.width * 0.42;
        let x = -segment + self.phase.clamp(0.0, 1.0) * (bounds.width + segment);
        let bar = canvas::Path::rounded_rectangle(
            iced::Point::new(x, 0.0),
            iced::Size::new(segment, height),
            radius,
        );
        frame.fill(&bar, self.ink);
        vec![frame.into_geometry()]
    }
}

/// The compact in-breakout bar: the room and its title, the clock, the help
/// request with its cooldown, and the red way back to Main, in one glass pill
/// (the prototype's `.hud-bar`).
fn breakout_hud<'a>(tokens: Tokens, lang: Lang, app: &'a App) -> Option<Element<'a, Message>> {
    let ui = &app.breakout;
    if !ui.in_breakout() {
        return None;
    }
    let now = crate::app::reaction_now_ms();
    let remaining = ui.remaining_secs(now);
    let ink = match countdown_tone(ui.is_closing(), remaining) {
        TimerTone::Normal | TimerTone::Amber => tokens.text,
        // The palette is monochrome; the final warning step is the one that
        // spends the danger token.
        TimerTone::Danger => tokens.danger,
    };
    let index = ui.my_room_index();
    let title = ui
        .tree
        .rooms
        .iter()
        .find(|room| room.index == index)
        .map(|room| room.title.clone())
        .unwrap_or_default();
    let room = text(i18n::fill(
        i18n::t(lang, K::BreakoutHudRoom),
        &[("k", index.to_string()), ("title", title)],
    ))
    .size(12);

    let cooldown = ui.help_cooldown_secs(now);
    let help_label = if cooldown > 0 {
        i18n::fill(
            i18n::t(lang, K::BreakoutHelpCooldown),
            &[("n", cooldown.to_string())],
        )
    } else {
        i18n::t(lang, K::BreakoutAskHelp).to_string()
    };
    let help = tip(
        button(control_icon(Icon::Help, color(tokens.text), 14.0, 0.0))
            .padding(size::S1)
            .on_press_maybe((cooldown == 0).then_some(Message::Breakout(BreakoutMsg::AskHelp)))
            .style(move |_, status| style::segment(tokens, status, false)),
        &help_label,
        tooltip::Position::Bottom,
    );
    let back = button(text(i18n::t(lang, K::BreakoutReturnMain)).size(11))
        .padding([size::S1, size::S3])
        .on_press(Message::Breakout(BreakoutMsg::ReturnToMain))
        .style(move |_, status| style::filled(tokens, status));

    Some(
        container(
            row![
                room,
                text(format_mmss(remaining)).size(12).color(color(ink)),
                help,
                back
            ]
            .spacing(size::S2)
            .align_y(Alignment::Center),
        )
        .padding(iced::Padding {
            top: size::S1,
            right: size::S1,
            bottom: size::S1,
            left: size::S3,
        })
        .style(move |_| style::glass_pill(tokens))
        .id(breakout_hud_id())
        .into(),
    )
}

/// The `widget::Id` of the in-breakout HUD pill.
pub(crate) fn breakout_hud_id() -> iced::widget::Id {
    iced::widget::Id::from("meeting-breakout-hud")
}

/// The host broadcast, above the stage and out of the controls' way: the
/// megaphone, the sentence, and its dismiss.
fn breakout_toast<'a>(tokens: Tokens, app: &'a App) -> Option<Element<'a, Message>> {
    let toast = app.breakout.toast.as_ref()?;
    if !toast_alive(toast.started_ms, crate::app::reaction_now_ms()) {
        return None;
    }
    let line = row![
        control_icon(Icon::Megaphone, color(tokens.text_muted), 15.0, 0.0),
        text(toast.text.as_str()).size(12),
        iced::widget::Space::new().width(Length::Fill),
        tip(
            button(control_icon(Icon::Close, color(tokens.text), 12.0, 0.0))
                .padding(size::S1)
                .on_press(Message::Breakout(BreakoutMsg::DismissToast))
                .style(move |_, status| style::quiet(tokens, status)),
            i18n::t(app.lang, K::CommonClose),
            tooltip::Position::Top,
        ),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    Some(
        container(line)
            .padding(iced::Padding {
                top: size::S1,
                right: size::S1,
                bottom: size::S1,
                left: size::S3,
            })
            .style(move |_| style::glass_pill(tokens))
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{Grid, TILE_H, TILE_W, TILES};

    #[test]
    fn the_dock_faces_flip_with_their_state() {
        // The icon-only dock keeps the old labels as its faces: the label is the
        // action a press takes, and "off" is the dashed red pill with the
        // crossed-out glyph. Pinned here because a tooltip's text is not in the
        // widget tree a headless test can search (`uitest` finds the controls by
        // their ids instead).
        let mic = |sending, control_enabled| {
            mic_face(crate::media::MicReply {
                sending,
                control_enabled,
            })
        };
        assert_eq!(mic(true, true), (K::RoomMicMute, false, Icon::Mic));
        assert_eq!(mic(false, true), (K::RoomMicUnmute, true, Icon::MicOff));
        assert_eq!(mic(false, false), (K::RoomMicHostMuted, true, Icon::MicOff));
        assert_eq!(cam_face(true), (K::RoomCam, false, Icon::Cam));
        assert_eq!(cam_face(false), (K::RoomCamOff, true, Icon::CamOff));
        assert_eq!(hand_label(false), K::RoomRaiseHand);
        assert_eq!(hand_label(true), K::RoomLowerHand);
    }

    #[test]
    fn the_dock_clock_is_zero_padded_hms() {
        // The dock's clock is tabular: every field two digits, so the row does
        // not shift as the seconds tick.
        assert_eq!(format_hms(0), "00:00:00");
        assert_eq!(format_hms(999), "00:00:00");
        assert_eq!(format_hms(1_000), "00:00:01");
        assert_eq!(format_hms(59_000), "00:00:59");
        assert_eq!(format_hms(60_000), "00:01:00");
        assert_eq!(format_hms(3_600_000), "01:00:00");
        assert_eq!(format_hms(868_000), "00:14:28");
        assert_eq!(format_hms(36_000_000), "10:00:00");
    }

    #[test]
    fn reaction_badges_phase_follows_age() {
        // A fresh badge starts at phase ~0 for its sender, grouped under the
        // participant id the broadcast was attributed to; a stale one climbs
        // towards 1 as it ages (the rise-and-fade input).
        let mut app = crate::app::test_model(crate::screens::Screen::Meeting);
        let now = crate::app::reaction_now_ms();
        app.reaction_overlay.add("p1", ReactionKind::Heart, 1, now);
        let grouped = reaction_badges_by_participant(&app);
        let badges = grouped.get("p1").expect("one sender");
        assert_eq!(badges.len(), 1);
        assert_eq!(badges[0].0, ReactionKind::Heart);
        assert!(
            badges[0].1 < 0.05,
            "a fresh badge starts near 0: {}",
            badges[0].1
        );

        // The same sender's older reaction reads a larger phase.
        app.reaction_overlay.add("p1", ReactionKind::Clap, 2, now);
        let aged = reaction_badges_by_participant(&app);
        let badges = aged.get("p1").expect("one sender");
        assert_eq!(badges.len(), 2);
        assert!(badges[1].1 >= badges[0].1);
    }

    /// A live session backed by a throwaway media handle pointed at an
    /// unreachable base: the thread reports `Failed` and exits, but `Live` is
    /// `Some`, which is the Stage's precondition. Same pattern as the app's own
    /// `live_for_tests`.
    fn live_for_tests() -> crate::screens::Live {
        let handle = crate::media::Handle::start(
            crate::media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: openroom_client_core::secret::Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        crate::screens::Live::new(handle, frames)
    }

    /// An app on the meeting screen with a live session: enough to drive the
    /// Stage's fullscreen/fit transitions, which only touch the model.
    fn app_with_live_stage() -> App {
        let mut app = crate::app::test_model(crate::screens::Screen::Meeting);
        app.meeting = Some(Meeting {
            grid: Grid::new(30),
            fps: 30,
            name: "An".into(),
            live: Some(live_for_tests()),
            mic: None,
            camera: None,
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        });
        app
    }

    fn speaking_entry(
        id: &str,
        name: &str,
        speaking: bool,
        mic_muted: bool,
    ) -> openroom_proto::ws::RosterEntry {
        openroom_proto::ws::RosterEntry {
            participant_id: id.into(),
            name: name.into(),
            role: "guest".into(),
            mic_muted,
            camera_off: false,
            host_muted: false,
            hand_raised: false,
            speaking,
        }
    }

    #[test]
    fn the_active_speaker_ring_is_the_open_mic_speakers_plus_this_client() {
        // The ring follows a roster entry's speaking flag only while its mic is
        // up, and the local meter rings this client's own name past the onset -
        // the same optimistic rule the media thread reports with. A stale
        // speaking flag on a muted mic must not ring, or a silenced participant
        // would look like the active speaker.
        let mut app = app_with_live_stage();
        if let Some(meeting) = app.meeting.as_mut() {
            meeting.name = "Me".into();
        }
        app.roster = vec![
            speaking_entry("ann", "Ann", true, false),
            speaking_entry("bob", "Bob", true, true),
            speaking_entry("cy", "Cy", false, false),
        ];
        app.mic_level = 0.0;
        let names = {
            let meeting = app.meeting.as_ref().expect("the live Stage is the fixture");
            speaking_names(&app, meeting)
        };
        assert!(names.contains("Ann"), "an open-mic speaker was not rung");
        assert!(
            !names.contains("Bob"),
            "a muted speaker was rung: {names:?}"
        );
        assert!(!names.contains("Cy"), "a silent entry was rung: {names:?}");
        assert!(!names.contains("Me"), "silence rang this client: {names:?}");

        app.mic_level = crate::media::SPEAKING_ONSET;
        let names = {
            let meeting = app.meeting.as_ref().expect("the live Stage is the fixture");
            speaking_names(&app, meeting)
        };
        assert!(
            names.contains("Me"),
            "the local meter did not ring this client"
        );
    }

    fn stage_fit(app: &App) -> Fit {
        app.meeting
            .as_ref()
            .and_then(|meeting| meeting.live.as_ref())
            .map(|live| live.fit)
            .expect("the live Stage is the fixture")
    }

    fn stage_pan(app: &App) -> [f32; 2] {
        app.meeting
            .as_ref()
            .and_then(|meeting| meeting.live.as_ref())
            .map(|live| live.pan)
            .expect("the live Stage is the fixture")
    }

    #[test]
    fn the_grid_is_square_at_m1s_tile_count() {
        // The layout assumes a full last row; if TILES stops dividing evenly
        // this test is where that is noticed, not on screen.
        assert_eq!(
            TILES % COLUMNS,
            0,
            "the tile count no longer fills {COLUMNS} columns"
        );
        assert_eq!(TILES / COLUMNS, COLUMNS, "the grid is no longer square");
    }

    #[test]
    fn the_picker_names_a_display_in_the_meetings_language() {
        // The capture backend reports numbers and a flag; the words are the
        // dock's. An English sentence in a Vietnamese session is the bug this
        // pins.
        let primary = TargetLabel::Monitor {
            number: 1,
            size: Some((1920, 1080)),
            primary: true,
        };
        assert_eq!(
            target_label(Lang::En, &primary),
            "1920x1080 (primary)",
            "the English sentence"
        );
        assert_eq!(
            target_label(Lang::Vi, &primary),
            format!(
                "1920x1080 ({})",
                i18n::t(Lang::Vi, K::RoomShareDisplayPrimary)
            ),
            "the Vietnamese sentence"
        );
        assert_ne!(
            target_label(Lang::En, &primary),
            target_label(Lang::Vi, &primary),
            "the picker said the same thing in both languages"
        );

        // The whole-screen fallback and a failed size read are words too.
        assert_eq!(
            target_label(Lang::En, &TargetLabel::WholeScreen),
            i18n::t(Lang::En, K::RoomShareDisplayWhole)
        );
        assert_eq!(
            target_label(
                Lang::En,
                &TargetLabel::Monitor {
                    number: 2,
                    size: None,
                    primary: false,
                }
            ),
            "Display 2"
        );

        // A window row is its title, in whichever language the meeting speaks:
        // the title is the backend's data, not a catalogue sentence, so it is
        // the same in both — but it must never fall through to a display word.
        let window = TargetLabel::Window {
            title: "OpenRoomShareTarget".to_string(),
            process_name: "chrome.exe".to_string(),
            minimized: false,
        };
        assert_eq!(target_label(Lang::En, &window), "OpenRoomShareTarget");
        assert_eq!(target_label(Lang::Vi, &window), "OpenRoomShareTarget");
        assert_ne!(
            target_label(Lang::Vi, &window),
            i18n::t(Lang::Vi, K::RoomShareDisplayWhole)
        );

        // A browser-tab row is its browser and its tab title, in brackets:
        // the window title stays out of the row because the tab is the
        // thing being shared.
        let tab = TargetLabel::BrowserTab {
            browser_name: "Chrome".to_string(),
            window_title: "Inbox - Gmail".to_string(),
            tab_title: "Inbox (2)".to_string(),
            is_active: true,
        };
        assert_eq!(target_label(Lang::En, &tab), "[Chrome] Inbox (2)");
        assert_eq!(target_label(Lang::Vi, &tab), "[Chrome] Inbox (2)");
    }

    #[test]
    fn a_long_window_title_is_cut_to_one_line() {
        // The picker row is a fixed-height line; a path-like title must not
        // stretch it, and the cut has to land on a character boundary so a
        // multi-byte title is not split mid-character.
        let long = "a".repeat(WINDOW_TITLE_MAX + 10);
        let cut = window_title(&long);
        assert_eq!(cut.chars().count(), WINDOW_TITLE_MAX + 3, "{cut:?}");
        assert!(cut.ends_with("..."), "{cut:?}");
        let vietnamese = "Cửa sổ rất dài tên với nhiều ký tự tiếng Việt có dấu cần được cắt gọn lại để vừa một dòng";
        let cut = window_title(vietnamese);
        assert_eq!(cut.chars().count(), WINDOW_TITLE_MAX + 3, "{cut:?}");
        assert!(cut.ends_with("..."), "{cut:?}");
        // A short title is returned whole, and a newline keeps only the first
        // line (the backend already collapsed it, but a stray one cannot split
        // the row).
        assert_eq!(window_title("OpenRoomShareTarget"), "OpenRoomShareTarget");
        assert_eq!(window_title("An\nBinh"), "An");
    }

    #[test]
    fn a_meeting_builds_from_a_grid_at_the_tile_size() {
        let meeting = Meeting {
            grid: Grid::new(30),
            fps: 30,
            name: "An".into(),
            live: None,
            mic: None,
            camera: None,
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        };
        assert_eq!(meeting.tiles().len(), TILES);
        // The stats sentence is built from the grid and names its rate.
        let line = stats(&meeting);
        assert!(line.starts_with("30"), "{line}");
        assert!(line.contains("ms"), "{line}");
        // The size the source was built at is the size the decoder will produce.
        assert_eq!((TILE_W, TILE_H), (640, 360));
    }

    #[test]
    fn the_stage_is_the_grid_until_someone_shares() {
        assert_eq!(stage_screen(false, false), StageScreen::Grid);
        assert_eq!(stage_screen(false, true), StageScreen::Grid);
        assert_eq!(stage_screen(true, false), StageScreen::Waiting);
        assert_eq!(stage_screen(true, true), StageScreen::Presenting);
    }

    #[test]
    fn a_share_without_a_picture_says_it_is_waiting() {
        // Not an empty black cell: a viewer would read that as a decode fault,
        // so the view draws the waiting sentence until the first keyframe lands.
        assert_eq!(stage_screen(true, false), StageScreen::Waiting);
        assert_ne!(stage_screen(true, false), StageScreen::Presenting);
    }

    #[test]
    fn a_local_share_names_itself_and_never_by_its_own_id() {
        // Defect A: the Stage banner painted the raw 32-hex participant id for
        // the sharer, because the local client is not in its own roster and
        // `presenter_label` falls back to the id. A remote presenter still falls
        // back to the id (the honest label for someone this client cannot name);
        // the local sharer says so in words. Reverting `stage_bar_title` to the
        // id fallback makes this fail.
        let hex = "81c4fe229d183afd1664a97df6e2b0a4";
        assert_eq!(
            stage_bar_title(Lang::Vi, Some(hex.to_string()), false),
            i18n::fill(
                i18n::t(Lang::Vi, K::StageSharing),
                &[("name", hex.to_string())]
            ),
        );
        let local = stage_bar_title(Lang::Vi, Some(hex.to_string()), true);
        assert_eq!(local, i18n::t(Lang::Vi, K::RoomShareSharing));
        assert!(
            !local.contains(hex),
            "the local sharer was named by its raw id: {local}"
        );
    }

    #[test]
    fn a_running_share_offers_one_stop_and_not_two() {
        // Defect C: the status sentence and the share control both offered
        // "Dừng chia sẻ", so two stop buttons sat on the bar at once. Only a
        // failure's sentence carries an action of its own (Dismiss). Reverting
        // the stop action onto the live-share arm makes this fail.
        let sharing = crate::media::ScreenReply {
            sharing: true,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        };
        assert!(
            share_status_action(Some(&sharing)).is_none(),
            "a running share drew a second stop on the status line"
        );
        let failed = crate::media::ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: Some("boom".into()),
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        };
        assert!(
            share_status_action(Some(&failed)).is_some(),
            "a failed share offered no dismiss"
        );
        // A paused tab share keeps its live sentence's replacement and offers
        // the way back to its tab, not Dismiss and not a second stop.
        let paused = crate::media::ScreenReply {
            sharing: true,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: true,
            tab_closed: false,
        };
        assert!(
            matches!(
                share_status_action(Some(&paused)),
                Some((K::RoomShareReturnToTab, Message::ReturnToSharedTab))
            ),
            "a paused tab share must offer Return to shared tab"
        );
        // A closed tab joins the closed window: Dismiss, no error.
        let tab_closed = crate::media::ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: true,
        };
        assert!(
            matches!(
                share_status_action(Some(&tab_closed)),
                Some((K::CommonDismiss, Message::DismissShareError))
            ),
            "a closed tab must offer Dismiss"
        );
        assert!(share_status_action(None).is_none());
    }

    #[test]
    fn the_pan_controls_stand_only_in_the_one_to_one_fit() {
        // The two ratio fits scale the whole picture, so an arrow press would be
        // a button that does nothing.
        assert!(!pan_controls(Fit::Cover, true));
        assert!(!pan_controls(Fit::Contain, true));
        assert!(pan_controls(Fit::Native1to1, true));
        // And 1:1 alone is not enough: with the whole picture on screen the five
        // arrows moved nothing, which is the redundancy iter-8's 04 showed.
        assert!(
            !pan_controls(Fit::Native1to1, false),
            "the pan controls were drawn for a picture that fits the Stage"
        );
    }

    #[test]
    fn the_views_scale_assumption_never_hides_a_control_that_works() {
        // The view cannot read the real scale factor (iced gives it to the
        // shader, not to layout), so it asks `one_to_one_overflows` with
        // `PAN_SCALE`. That approximation is only acceptable in one direction: at
        // a real factor of 1 or more the device cell is never smaller than the
        // logical one, so a picture the view calls small is small for real, and
        // the control row is never withheld from a picture that needs it. (It can
        // still be drawn where a HiDPI cell makes the press a no-op; the clamp in
        // `fit_transform` then turns that press into no movement.) Uses the
        // production constant, so changing it to an unsound value fails here.
        let cases = [
            (1920_u32, 1080_u32, 1500.0_f32, 800.0_f32),
            (1920, 1080, 1920.0, 1000.0),
            (1600, 900, 1500.0, 800.0),
            (960, 1038, 1900.0, 800.0),
            (320, 180, 1500.0, 800.0),
            (3840, 2160, 1920.0, 1080.0),
        ];
        for (src_w, src_h, cell_w, cell_h) in cases {
            for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0, 3.0] {
                if !tile::one_to_one_overflows(src_w, src_h, cell_w, cell_h, PAN_SCALE) {
                    assert!(
                        !tile::one_to_one_overflows(src_w, src_h, cell_w, cell_h, scale),
                        "{src_w}x{src_h} in {cell_w}x{cell_h} at {scale}: the view hides a \
                         control the device cell needs"
                    );
                }
            }
        }
    }

    #[test]
    fn a_long_presenter_name_is_cut_to_one_line() {
        // The bar shares its row with the fits and the way out, so a name that
        // wraps pushes them off it.
        assert_eq!(one_line("WebHost"), "WebHost");
        let long = "a".repeat(NAME_MAX + 10);
        let cut = one_line(&long);
        assert_eq!(cut.chars().count(), NAME_MAX + 1, "{cut:?}");
        assert!(cut.ends_with('…'), "{cut:?}");
        // A multi-byte name is cut on a character boundary, not mid-character.
        let vietnamese = "Nguyễn Văn Đạt đang chia sẻ màn hình của cả nhóm";
        let cut = one_line(vietnamese);
        assert_eq!(cut.chars().count(), NAME_MAX + 1, "{cut:?}");
        assert!(cut.ends_with('…'), "{cut:?}");
        // A pasted name can carry a newline. The bar is one fixed-height row, so
        // only the first line is ever visible: keep that and drop the rest
        // rather than letting it be clipped mid-glyph.
        assert_eq!(one_line("An\nBinh"), "An");
        assert_eq!(one_line("An\r\nBinh"), "An");
    }

    #[test]
    fn a_share_opens_whole_not_cropped() {
        // The Stage's first fit is `Contain`; `Cover` stays the grid tile's fit.
        // A share that opened cropped was the live defect this pins shut.
        assert_eq!(crate::screens::STAGE_FIT, Fit::Contain);
        assert_ne!(crate::screens::STAGE_FIT, Fit::Cover);
    }

    #[test]
    fn a_lone_grid_tile_keeps_a_camera_ratio() {
        // iter-6 `06-stopped-grid.png`: one camera filled the row's height at
        // 1/COLUMNS of its width and the shader cropped it into a ~194x775
        // band. A cell must stay 16:9 whatever the tile count.
        let cell = grid_cell(iced::Size::new(1920.0, 1080.0), gallery_columns(1), 1);
        assert!(
            (cell.width / cell.height - 16.0 / 9.0).abs() < 1e-3,
            "lone tile is {}x{} (ratio {:.3})",
            cell.width,
            cell.height,
            cell.width / cell.height
        );
        assert!(
            cell.height < 400.0,
            "a lone tile took {} of the 1080 px stage",
            cell.height
        );
    }

    #[test]
    fn two_and_three_participants_get_equal_cards_and_a_real_gutter() {
        // The Step-4 defect: after a share ended, two or three solid-black
        // pictures sat in a five-wide row at ~1/5 width, so the room read as one
        // flat rectangle. Each count up to a full row now takes one column per
        // card, and the cells plus the gutters plus the canvas margin fit.
        let avail = iced::Size::new(1920.0, 1080.0);
        for count in 2..=COLUMNS {
            let cols = gallery_columns(count);
            assert_eq!(cols, count, "{count} cards took {cols} columns");
            let rows = count.div_ceil(cols);
            let cell = grid_cell(avail, cols, rows);

            // 16:9, the shape a camera is captured in.
            assert!(
                (cell.width / cell.height - 16.0 / 9.0).abs() < 1e-3,
                "{count} cards: {}x{} is not 16:9",
                cell.width,
                cell.height
            );
            // The whole grid, gutters included, fits the canvas with its margin.
            let used_w = cols as f32 * cell.width + (cols as f32 - 1.0) * GRID_GUTTER;
            assert!(
                used_w + 2.0 * GRID_PAD <= avail.width + 1e-3,
                "{count} cards use {used_w} px of {}",
                avail.width
            );
            // Equal cards: every cell is the same box.
            assert!(cell.width > 1.0 && cell.height > 1.0);
            // The canvas margin and the gap between neighbours, measured from the
            // laid-out row rather than restating the constants. These are the
            // floors the operator sees as "a grid"; zeroing the gutter or the
            // margin fails here.
            let margin = (avail.width - used_w) / 2.0;
            assert!(margin >= 12.0, "{count} cards: only {margin:.1} px margin");
            let pitch = cell.width + GRID_GUTTER;
            let gap = pitch - cell.width;
            assert!(gap >= 10.0, "{count} cards: only {gap:.1} px between cards");
        }
        // One and a full row keep their old shapes: one card is capped, 25 is 5×5.
        assert_eq!(gallery_columns(1), 1);
        assert_eq!(gallery_columns(COLUMNS), COLUMNS);
        assert_eq!(gallery_columns(crate::grid::TILES), COLUMNS);
        assert_eq!(crate::grid::TILES / COLUMNS, COLUMNS);
    }

    #[test]
    fn a_card_insets_its_picture_inside_its_frame() {
        // A container draws its border *before* its child, so a picture that
        // filled the cell would paint over the frame and the rounding. The inset
        // must clear the frame, and it must be big enough that the shader's square
        // corner stays inside the 14 px rounded frame (>= 14 * (1 - 1/√2) ≈ 4.1).
        const {
            assert!(
                CARD_INSET >= 4.1,
                "the inset is too small to clear the frame's rounded corner"
            )
        };
        // Even the smallest cell of the budget grid keeps picture pixels.
        let cell = grid_cell(
            iced::Size::new(1920.0, 1080.0),
            COLUMNS,
            crate::grid::TILES / COLUMNS,
        );
        assert!(cell.width - 2.0 * CARD_INSET > 1.0);
        assert!(cell.height - 2.0 * CARD_INSET > 1.0);
    }

    #[test]
    fn every_grid_row_keeps_the_camera_ratio_and_fits() {
        // A full 5x5 grid and a 6-row grid (30 participants) both have to fit
        // the stage without losing the ratio or overflowing it.
        for rows in [COLUMNS, COLUMNS + 1] {
            let cell = grid_cell(iced::Size::new(1920.0, 1080.0), COLUMNS, rows);
            assert!(
                (cell.width / cell.height - 16.0 / 9.0).abs() < 1e-3,
                "{rows} rows: {}x{} is not 16:9",
                cell.width,
                cell.height
            );
            let used =
                rows as f32 * cell.height + (rows as f32 - 1.0) * GRID_GUTTER + 2.0 * GRID_PAD;
            assert!(
                used <= 1080.0 + 1e-3,
                "{rows} rows use {used} px of the 1080 px stage"
            );
        }
    }

    #[test]
    fn the_fullscreen_button_names_the_mode_it_switches_to() {
        // While windowed it offers fullscreen; while fullscreen it offers the
        // way back. (The old defect was a single fit control whose pressed
        // state showed the mode it would switch *to*, not the one in force;
        // there was no fullscreen control at all.)
        assert_eq!(fullscreen_label(false), K::StageFullscreen);
        assert_eq!(fullscreen_label(true), K::StageWindowed);
    }

    #[test]
    fn entering_fullscreen_refits_the_stage_whole() {
        // The defect: pressing Fullscreen while 1:1 was active left the Stage
        // stuck at 1:1, a small picture floating in the middle of a fullscreen
        // window. Entering fullscreen must open on the room's Stage fit (`Contain`)
        // with the pan centred, so the picture fills the Stage at once. The fit
        // buttons read `live.fit == fit`, so `Contain` is the one marked pressed.
        let mut app = app_with_live_stage();
        let _ = on_stage(&mut app, StageMsg::SetFit(Fit::Native1to1));
        assert_eq!(stage_fit(&app), Fit::Native1to1);
        // A panned 1:1 is the shape the operator was left in: the offset has to
        // be centred too, or the fullscreen Stage opens off the picture's edge.
        let _ = on_stage(&mut app, StageMsg::Pan(PAN_STEP, PAN_STEP));
        assert_ne!(stage_pan(&app), [0.0, 0.0], "the pan did not move");

        // Negative control: a 1:1 chosen while windowed is not reset by anything
        // short of the fullscreen transition. Without this the `Contain` below
        // could be a global reset that also threw away a deliberate 1:1.
        let mut windowed = app_with_live_stage();
        let _ = on_stage(&mut windowed, StageMsg::SetFit(Fit::Native1to1));
        let _ = on_stage(&mut windowed, StageMsg::Pan(PAN_STEP, PAN_STEP));
        assert_eq!(stage_fit(&windowed), Fit::Native1to1);
        assert_ne!(stage_pan(&windowed), [0.0, 0.0]);

        let _ = on_stage(&mut app, StageMsg::SetFullscreen(true));
        assert_eq!(
            stage_fit(&app),
            Fit::Contain,
            "fullscreen left the Stage at 1:1"
        );
        assert_eq!(stage_pan(&app), [0.0, 0.0]);
    }

    #[test]
    fn a_fit_chosen_in_fullscreen_survives_the_way_back() {
        // Entering fullscreen refits to `Contain`, but the user may still choose
        // 1:1 inside it, and leaving fullscreen must not refit that choice away.
        let mut app = app_with_live_stage();
        let _ = on_stage(&mut app, StageMsg::SetFit(Fit::Native1to1));
        let _ = on_stage(&mut app, StageMsg::SetFullscreen(true));
        let _ = on_stage(&mut app, StageMsg::SetFit(Fit::Native1to1));
        assert_eq!(stage_fit(&app), Fit::Native1to1);

        let _ = on_stage(&mut app, StageMsg::SetFullscreen(false));
        assert_eq!(
            stage_fit(&app),
            Fit::Native1to1,
            "leaving fullscreen refitted the Stage"
        );
    }

    #[test]
    fn the_echo_warning_stands_only_without_a_canceller() {
        use crate::media::AecChoice;
        // A live, un-acknowledged microphone on the explicit
        // `OPENROOM_AEC=off`/`headset-only` opt-out: warn.
        assert!(echo_warning_visible(true, false, AecChoice::HeadsetOnly));
        // The acknowledgement silences it for this meeting.
        assert!(!echo_warning_visible(true, true, AecChoice::HeadsetOnly));
        // A canceller that actually cancels makes the warning false.
        assert!(!echo_warning_visible(true, false, AecChoice::Aec3));
        assert!(!echo_warning_visible(true, false, AecChoice::Nlms));
        // The shipped default (AEC3) hides it too.
        assert!(!echo_warning_visible(true, false, AecChoice::default()));
        // No microphone: nothing to warn about.
        assert!(!echo_warning_visible(false, false, AecChoice::HeadsetOnly));
    }

    #[test]
    fn a_file_card_shows_the_own_offer_status_and_gates_withdraw() {
        // An own offer that is still up shows Sharing (with the live upload
        // count), never Download; after Withdraw it is a muted status with no
        // Withdraw control left to re-send.
        let mut offer = FileOffer::new(1, 42, "Bob", "a.pdf", 10);
        assert_eq!(file_card_action(&offer, false, 0), FileCardAction::Download);
        assert_eq!(
            file_card_action(&offer, true, 2),
            FileCardAction::Sharing { active_uploads: 2 }
        );
        offer.status = OfferStatus::Withdrawn;
        assert_eq!(
            file_card_action(&offer, true, 0),
            FileCardAction::Settled {
                status: K::RoomFileWithdrawn
            },
            "a withdrawn own offer still offered Withdraw"
        );
        offer.status = OfferStatus::SenderLeft;
        assert_eq!(
            file_card_action(&offer, false, 0),
            FileCardAction::Settled {
                status: K::RoomFileSenderLeft
            }
        );
        // A failure names its reason whether it is an own or a peer offer.
        offer.status = OfferStatus::Failed {
            reason: "Timed out".to_string(),
        };
        assert_eq!(
            file_card_action(&offer, true, 0),
            FileCardAction::Failed {
                reason: "Timed out".to_string()
            }
        );
        // The running states are the receiver's.
        offer.status = OfferStatus::Downloading { progress: 0.5 };
        assert_eq!(
            file_card_action(&offer, false, 0),
            FileCardAction::Downloading { progress: 0.5 }
        );
        offer.status = OfferStatus::Completed {
            saved_path: PathBuf::from("saved/a.pdf"),
        };
        assert_eq!(
            file_card_action(&offer, false, 0),
            FileCardAction::Completed {
                saved_path: PathBuf::from("saved/a.pdf")
            }
        );
    }

    #[test]
    fn fullscreen_never_crops_the_shared_picture() {
        // Fullscreen is the whole window, and the window is not the picture's
        // aspect. `Cover` fills it by cropping - a shared sidebar, taskbar or
        // document header simply leaves the screen - so fullscreen keeps the
        // room's fit, which opens at `Contain` (the whole picture, letterboxed).
        // The previous pass forced `Cover` here; this pins it back.
        assert_eq!(fullscreen_fit(Fit::Contain), Fit::Contain);
        assert_ne!(
            fullscreen_fit(Fit::Contain),
            Fit::Cover,
            "fullscreen must never crop the shared content"
        );
        // The explicit 1:1 zoom is the room's own choice and is left alone (its
        // pan survives); a stored crop is refused - fullscreen shows the whole
        // picture.
        assert_eq!(fullscreen_fit(Fit::Native1to1), Fit::Native1to1);
        assert_eq!(fullscreen_fit(Fit::Cover), Fit::Contain);
    }

    #[test]
    fn the_ink_layer_maps_through_the_letterboxed_picture() {
        // The pen fits a content rect of the source's aspect into its bounds.
        // A fullscreen `Contain` Stage letterboxes the picture inside the
        // window, so the ink must map through the picture's own aspect - the
        // same rect the shader draws - never the window's, which would put a
        // stroke outside the picture.
        let (w, h) = (1180.0_f32, 820.0_f32);
        let source = Some((1920_u32, 1080_u32));
        let aspect = ink_aspect(source, w, h);
        assert!((aspect - 16.0 / 9.0).abs() < 1e-6, "{aspect}");
        let rect = openroom_client_core::canvas::ContentRect::fit_contain(w, h, aspect);
        // The picture rect really is letterboxed, so the fixture proves the
        // mapping matters rather than restating the fix.
        assert!(rect.h < h - 1.0, "{rect:?}");
        assert!(
            (rect.w - w).abs() < 1e-3,
            "the wide source fills the width: {rect:?}"
        );
        // With no source size yet, the box's own aspect is the honest fallback.
        assert!((ink_aspect(None, 640.0, 360.0) - 16.0 / 9.0).abs() < 1e-6);
    }

    #[test]
    fn a_fullscreen_picture_has_no_frame_and_no_radius() {
        // The picture is the window in fullscreen: a 22 px radius would clip
        // its corners and show the desktop through them, and a card fill would
        // frame a picture that is meant to be edge-to-edge.
        let tokens = crate::theme::tokens(false);
        assert_eq!(
            picture_style(tokens, false).border.radius,
            iced::border::Radius::from(size::RADIUS_XL)
        );
        let full = picture_style(tokens, true);
        assert_eq!(full.border.radius, iced::border::Radius::default());
        assert!(
            full.background.is_none(),
            "the fullscreen picture is a card"
        );
    }

    #[test]
    fn the_annotation_bar_is_clamped_into_the_stage() {
        // The bar cannot leave the Stage: the clamp is the Stage minus the
        // bar's upper-bound size, so a narrow Stage leaves no room to move
        // rather than a negative extent.
        assert_eq!(
            ann_bar_clamp_max(iced::Size::new(1180.0, 820.0)),
            iced::Point::new(460.0, 768.0)
        );
        assert_eq!(
            ann_bar_clamp_max(iced::Size::new(760.0, 520.0)),
            iced::Point::new(40.0, 468.0)
        );
        assert_eq!(
            ann_bar_clamp_max(iced::Size::new(400.0, 300.0)),
            iced::Point::new(0.0, 248.0)
        );
        // The default seat is centred below the header/status band: the foot
        // of the Stage is where the dock, the camera strip and the call
        // controls live, and the top band is the room heading/status pill.
        let seat = ann_bar_default_place(iced::Size::new(1180.0, 820.0));
        assert_eq!(seat.x, (1180.0 - ANN_CARD_MAX_W) / 2.0);
        assert_eq!(seat.y, ANN_DEFAULT_TOP);
        assert_eq!(ANN_DEFAULT_TOP, ANN_HEADER_H + ANN_HEADER_GAP);
        assert_eq!(ANN_HEADER_GAP, 10.0);
        // A Stage too short for the default top clamps to the bottom reserve,
        // never below zero or above the Stage.
        assert_eq!(ann_bar_default_place(iced::Size::new(600.0, 40.0)).y, 0.0);
    }

    #[test]
    fn ann_bar_place_in_uses_the_default_or_a_clamped_stored_seat() {
        let avail = iced::Size::new(1180.0, 820.0);
        let empty = AnnBarPlace::default();
        assert_eq!(
            ann_bar_place_in(&empty, avail),
            ann_bar_default_place(avail)
        );
        let stored = AnnBarPlace {
            pos: Some(iced::Point::new(5000.0, 5000.0)),
            avail: Some(avail),
        };
        assert_eq!(ann_bar_place_in(&stored, avail), ann_bar_clamp_max(avail));
        let inside = AnnBarPlace {
            pos: Some(iced::Point::new(120.0, 200.0)),
            avail: Some(avail),
        };
        assert_eq!(
            ann_bar_place_in(&inside, avail),
            iced::Point::new(120.0, 200.0)
        );
    }

    #[test]
    fn a_stored_annotation_seat_is_clamped_into_a_smaller_stage() {
        // A position saved in a larger window must not strand the bar off
        // screen when the window shrinks.
        let small = iced::Size::new(760.0, 520.0);
        assert_eq!(
            ann_bar_clamp_place(iced::Point::new(900.0, 700.0), small),
            ann_bar_clamp_max(small)
        );
        assert_eq!(
            ann_bar_clamp_place(iced::Point::new(20.0, 30.0), small),
            iced::Point::new(20.0, 30.0)
        );
    }

    #[test]
    fn the_default_annotation_seat_clears_the_header_status_and_foot_of_the_stage() {
        // Windowed and fullscreen are the same function: the Stage is the
        // space it got, whatever chrome surrounds it, so checking Stage sizes
        // covers both layouts — including the operator's five resolutions.
        let pen_home = iced::Rectangle::new(
            crate::pen::DOCK_HOME,
            iced::Size::new(crate::pen::DOCK_W, crate::pen::DOCK_UNFOLDED_H),
        );
        for (w, h) in [
            (1096.0, 988.0),
            (1180.0, 820.0),
            (1280.0, 800.0),
            (1440.0, 900.0),
            (1920.0, 1080.0),
        ] {
            let avail = iced::Size::new(w, h);
            let rect = iced::Rectangle::new(
                ann_bar_default_place(avail),
                iced::Size::new(avail.width.min(ANN_CARD_MAX_W), ANN_CARD_MAX_H),
            );
            // Inside the viewport.
            assert!(rect.x >= 0.0 && rect.y >= 0.0, "{rect:?}");
            assert!(rect.x + rect.width <= avail.width, "{rect:?}");
            assert!(rect.y + rect.height <= avail.height, "{rect:?}");
            // Zero overlap with the room-heading/header band, with at least a
            // 10 px gap below its bottom edge.
            let header =
                iced::Rectangle::new(iced::Point::ORIGIN, iced::Size::new(w, ANN_HEADER_H));
            assert!(
                !rect.intersects(&header),
                "{w}x{h}: the default bar overlaps the room heading: {rect:?} vs {header:?}"
            );
            assert!(
                rect.y >= header.y + header.height + ANN_HEADER_GAP - 0.01,
                "{w}x{h}: gap below the heading is under 10 px: {rect:?} vs {header:?}"
            );
            // Zero overlap with the right-hand status/network pill band.
            let status_w = w.min(ANN_STATUS_PILL_W);
            let status = iced::Rectangle::new(
                iced::Point::new(w - status_w, 0.0),
                iced::Size::new(status_w, ANN_HEADER_H),
            );
            assert!(
                !rect.intersects(&status),
                "{w}x{h}: the default bar overlaps the status pill: {rect:?} vs {status:?}"
            );
            // Above the dock's band at the foot...
            assert!(
                rect.y + rect.height <= avail.height - ANN_TOOLBAR_DOCK_CLEARANCE,
                "{rect:?} reaches the dock band"
            );
            // ... the camera strip ...
            let strip = iced::Rectangle::new(
                iced::Point::new(0.0, avail.height - THUMB_H - size::S2),
                iced::Size::new(avail.width, THUMB_H + size::S2),
            );
            assert!(!rect.intersects(&strip), "{rect:?} covers {strip:?}");
            // ... and the pen dock's home rect.
            assert!(!rect.intersects(&pen_home), "{rect:?} covers {pen_home:?}");
        }
    }

    #[test]
    fn the_pen_dock_clamps_to_the_stage_minus_an_open_drawer() {
        let avail = iced::Size::new(1180.0, 820.0);
        assert_eq!(pen_dock_bounds(avail, false), avail);
        let drawer_reserve = DRAWER_W + size::S3 * 2.0;
        let with_drawer = pen_dock_bounds(avail, true);
        assert_eq!(with_drawer.width, avail.width - drawer_reserve);
        // At the shipped 980x640 window with the drawer open the dock's right
        // edge stays left of the drawer's column, and the bottom clamps up.
        let bounds = pen_dock_bounds(iced::Size::new(980.0, 640.0), true);
        assert_eq!(bounds.width, 980.0 - drawer_reserve);
        let place = pen_dock_place(
            iced::Point::new(9999.0, 9999.0),
            bounds,
            crate::pen::DOCK_UNFOLDED_H,
        );
        assert!(
            place.x + crate::pen::DOCK_W <= bounds.width + 0.01,
            "{place:?} enters the drawer column in {bounds:?}"
        );
        assert_eq!(place.y, 640.0 - crate::pen::DOCK_UNFOLDED_H);
        // Without the drawer the whole Stage width is usable.
        let full = pen_dock_bounds(iced::Size::new(980.0, 640.0), false);
        assert_eq!(
            pen_dock_place(iced::Point::new(9999.0, 0.0), full, 40.0).x,
            980.0 - crate::pen::DOCK_W
        );
        // A negative position clamps to the origin corner.
        assert_eq!(
            pen_dock_place(iced::Point::new(-20.0, -20.0), full, 40.0),
            iced::Point::new(0.0, 0.0)
        );
    }

    #[test]
    fn only_a_running_camera_has_no_header_status_line() {
        assert!(
            camera_state_key(CameraState::Running).is_none(),
            "a healthy running camera must draw no status text"
        );
        for state in [
            CameraState::Off,
            CameraState::Opening,
            CameraState::Lost,
            CameraState::Retrying,
            CameraState::Paused,
            CameraState::Stopped,
        ] {
            let key = camera_state_key(state).expect("an abnormal state has a localized key");
            for lang in [Lang::En, Lang::Vi] {
                let localized = i18n::t(lang, key);
                assert!(!localized.is_empty(), "{state:?} has no {lang:?} text");
                assert_ne!(
                    localized, "camera on",
                    "{state:?} must not show the stray running label"
                );
            }
            assert_ne!(
                i18n::t(Lang::En, key),
                state.label(),
                "{state:?}: the header should use the localized status key, not the raw English label"
            );
        }
    }

    #[test]
    fn a_window_space_drag_moves_the_annotation_bar_one_to_one() {
        let avail = iced::Size::new(1180.0, 820.0);
        let origin = iced::Point::new(20.0, 20.0);
        let anchor = iced::Point::new(100.0, 100.0);
        // A +420/+310 pointer jump (window space) moves the card exactly that
        // far: the grip's own offset never contracts the travel.
        assert_eq!(
            ann_bar_drag_place(origin, anchor, iced::Point::new(520.0, 410.0), avail),
            iced::Point::new(440.0, 330.0)
        );
        // Only the Stage's edge clamps it.
        assert_eq!(
            ann_bar_drag_place(origin, anchor, iced::Point::new(10_000.0, 10_000.0), avail),
            ann_bar_clamp_max(avail)
        );
    }

    #[test]
    fn an_annotation_drag_cancels_to_none() {
        let mut drag = Some(crate::pen::DragState {
            anchor: iced::Point::new(100.0, 100.0),
            origin: iced::Point::new(230.0, 12.0),
        });
        ann_bar_drag_end(&mut drag);
        assert_eq!(drag, None);
    }
}
