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

use iced::widget::{button, column, container, row, scrollable, shader, text};
use iced::{Alignment, Element, Length, Task};

use crate::app::{App, Message};
use crate::i18n::{self, K, Lang};
use crate::screens::Meeting;
use crate::screens::frame;
use crate::style;
use crate::theme::{Tokens, color, size};
use crate::tile::{Fit, Tile};

/// Columns in the grid. 25 tiles is 5×5, so the shape is square and every tile
/// is the same size — a ragged last row would make one tile's cost different
/// from its neighbours' and blur the measurement.
const COLUMNS: usize = 5;

/// The camera strip's height under a shared screen, in logical pixels. Fixed so
/// the Stage takes every pixel the strip does not, whatever the room's size.
const THUMB_H: f32 = 112.0;

/// One thumbnail's width: 16:9 at [`THUMB_H`], the shape a camera is captured
/// in. The strip scrolls horizontally when the room holds more people than fit,
/// rather than shrinking every tile to nothing or stretching one to the full
/// window — a single camera used to be a 1200 px band.
const THUMB_W: f32 = 199.0;

/// How many cameras the strip shows. A room larger than this keeps the Stage and
/// its first cameras rather than shrinking every thumbnail to nothing; the
/// participant count is in the header.
const MAX_THUMBS: usize = 12;

/// One press of a pan control, in source pixels.
const PAN_STEP: f32 = 120.0;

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

/// The Stage's state from the two facts the model holds: whether there is a
/// presenter slot at all, and whether a picture has arrived for it.
pub fn stage_screen(presenting: bool, has_picture: bool) -> StageScreen {
    match (presenting, has_picture) {
        (false, _) => StageScreen::Grid,
        (true, false) => StageScreen::Waiting,
        (true, true) => StageScreen::Presenting,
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
        let mode = if on {
            iced::window::Mode::Fullscreen
        } else {
            iced::window::Mode::Windowed
        };
        return iced::window::latest()
            .and_then(move |id| iced::window::set_mode::<Message>(id, mode));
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
        StageMsg::SetFullscreen(_) => {}
    }
    Task::none()
}

/// Whether the pan controls are drawn. Only the 1:1 fit pans, so the arrows
/// would be dead buttons in the two ratio modes.
pub fn pan_controls(fit: Fit) -> bool {
    fit.pans()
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

pub fn view<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;

    let Some(meeting) = &app.meeting else {
        // The screen is only selected once a meeting exists; this is the honest
        // empty state rather than a panic.
        return frame(tokens, app, text(i18n::t(lang, K::GridTitle)).size(16));
    };

    let live = meeting.live.is_some();
    let show_stats = app.show_stats;

    // One line: what this screen is, and the opt-in for the numbers. The page's
    // own description, the running numbers and the decode report live behind
    // `Stats`, because six lines of counters took a third of the window from the
    // Stage on every launch.
    let mut top = row![
        text(i18n::t(
            lang,
            if live { K::GridLiveTitle } else { K::GridTitle }
        ))
        .size(18)
    ]
    .spacing(size::S3)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    top = top.push(iced::widget::Space::new().width(Length::Fill));
    top = top.push(
        button(text(i18n::t(lang, K::StatsToggle)).size(11))
            .padding([size::S1, size::S3])
            .on_press(Message::ToggleStats)
            .style(move |_, status| style::segment(tokens, status, show_stats)),
    );

    let mut head = column![top].spacing(size::S2).width(Length::Fill);

    // The camera's own state, and its loss/retry counters while it is
    // recovering: what makes "it recovered" a fact on the screen rather than a
    // guess from a button that flipped back. One line, always on: a stale "on"
    // or a silently dead toggle is the one thing this screen must never show.
    if let Some(camera) = meeting.camera.as_ref() {
        let line = if camera.is_recovering() {
            format!(
                "{} · lost {} · retries {}",
                camera.state.label(),
                camera.counters.lost,
                camera.counters.retries
            )
        } else {
            camera.state.label().to_string()
        };
        head = head.push(text(line).size(11).color(color(tokens.text_muted)));
        // The reason the device is down, not only that it is: a camera held by
        // another application otherwise looks like a dead toggle. Gated on
        // `is_recovering()` so it clears the moment the camera runs again; the
        // supervisor clears `last_error` only when a frame flows.
        if camera.is_recovering()
            && let Some(reason) = camera.last_error.as_deref()
        {
            head = head.push(
                text(i18n::fill(
                    i18n::t(lang, K::RoomCamError),
                    &[("reason", reason.to_string())],
                ))
                .size(11)
                .color(color(tokens.danger)),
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

    let body = column![
        head,
        stage(tokens, lang, meeting, app.window_fullscreen),
        dock(tokens, lang, meeting, app.headphones_ack)
    ]
    .spacing(size::S4)
    .width(Length::Fill)
    .height(Length::Fill);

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

/// The body: the Stage when the room shares a screen this client can see, the
/// camera grid otherwise. A share takes the room's main area — the presenter's
/// picture is what a meeting is looking at — and the cameras move to a strip
/// beneath it rather than disappearing.
fn stage<'a>(
    tokens: Tokens,
    lang: Lang,
    meeting: &'a Meeting,
    fullscreen: bool,
) -> Element<'a, Message> {
    let picture = meeting.stage_tile();
    let presenting = meeting.is_presenting();
    match stage_screen(presenting, picture.is_some()) {
        StageScreen::Grid => grid_stage(tokens, meeting),
        StageScreen::Waiting => share_stage(tokens, lang, meeting, None, fullscreen),
        StageScreen::Presenting => share_stage(tokens, lang, meeting, picture, fullscreen),
    }
}

/// The shared screen and the camera strip under it.
fn share_stage<'a>(
    tokens: Tokens,
    lang: Lang,
    meeting: &'a Meeting,
    picture: Option<Tile>,
    fullscreen: bool,
) -> Element<'a, Message> {
    let screen: Element<'a, Message> = match picture {
        Some(tile) => tile_cell(tokens, tile),
        None => container(
            column![
                text(i18n::t(lang, K::StageTitle)).size(16),
                text(i18n::t(lang, K::StageWaiting))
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
        .style(move |_| style::stage(tokens))
        .into(),
    };

    // The cameras keep their place, so a share never hides the people: the same
    // decoded pictures at a fixed 16:9 thumbnail, and the render governor's
    // decision applies to them exactly as it did in the grid. The row scrolls
    // sideways when the room outgrows the window; a single camera used to fill
    // the whole width as a 1200 px band.
    let mut strip = row![]
        .spacing(size::S2)
        .align_y(Alignment::Center)
        .height(Length::Fixed(THUMB_H));
    for tile in meeting.camera_tiles().into_iter().take(MAX_THUMBS) {
        strip = strip.push(
            container(shader(tile).width(Length::Fill).height(Length::Fill))
                .width(Length::Fixed(THUMB_W))
                .height(Length::Fixed(THUMB_H))
                .style(move |_| style::tile(tokens)),
        );
    }

    column![
        stage_bar(tokens, lang, meeting, fullscreen),
        screen,
        scrollable(strip)
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new()
            ))
            .width(Length::Fill)
            .height(Length::Fixed(THUMB_H))
    ]
    .spacing(size::S2)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// The Stage's own bar: who is sharing, one button per fit (the pressed one is
/// the mode in force), a fullscreen toggle, and — in 1:1 — the pan controls. The
/// room's share policy appears here when it is the reason this
/// client has no share control of its own.
fn stage_bar<'a>(
    tokens: Tokens,
    lang: Lang,
    meeting: &'a Meeting,
    fullscreen: bool,
) -> Element<'a, Message> {
    let mut bar = row![]
        .spacing(size::S2)
        .align_y(Alignment::Center)
        .width(Length::Fill);

    // Who is sharing, in the bar's own words. The desktop client has no
    // display-name roster, so the presenter's participant id is the name it can
    // honestly show; without an id it falls back to the generic title.
    let who = meeting
        .live
        .as_ref()
        .and_then(|live| live.share.presenter.clone());
    let title = match who {
        Some(name) => text(i18n::fill(
            i18n::t(lang, K::StageSharing),
            &[("name", name)],
        ))
        .size(12),
        None => text(i18n::t(lang, K::StageTitle)).size(12),
    };
    bar = bar.push(container(title.color(color(tokens.text_muted))).width(Length::Fill));

    if let Some(live) = meeting.live.as_ref() {
        // One button per shape: the whole picture, one source pixel per device
        // pixel, and the window's own fullscreen. The pressed style marks the
        // mode in force, so the bar never lies about what the Stage is doing —
        // the old single control named the mode it would switch *to*, which read
        // as "Fit" while the picture was still cropped.
        for (fit, key) in [
            (Fit::Contain, K::StageFitContain),
            (Fit::Native1to1, K::StageFitNative),
        ] {
            bar = bar.push(
                button(text(i18n::t(lang, key)).size(12))
                    .padding([size::S1, size::S3])
                    .on_press(Message::Stage(StageMsg::SetFit(fit)))
                    .style(move |_, status| style::segment(tokens, status, live.fit == fit)),
            );
        }
        bar = bar.push(
            button(text(i18n::t(lang, fullscreen_label(fullscreen))).size(12))
                .padding([size::S1, size::S3])
                .on_press(Message::Stage(StageMsg::SetFullscreen(!fullscreen)))
                .style(move |_, status| style::segment(tokens, status, fullscreen)),
        );
        if pan_controls(live.fit) {
            for (label, msg) in [
                (K::StagePanLeft, StageMsg::Pan(-PAN_STEP, 0.0)),
                (K::StagePanRight, StageMsg::Pan(PAN_STEP, 0.0)),
                (K::StagePanUp, StageMsg::Pan(0.0, -PAN_STEP)),
                (K::StagePanDown, StageMsg::Pan(0.0, PAN_STEP)),
            ] {
                bar = bar.push(
                    button(text(i18n::t(lang, label)).size(12))
                        .padding([size::S1, size::S2])
                        .on_press(Message::Stage(msg))
                        .style(move |_, status| style::dock_button(tokens, status, true)),
                );
            }
            bar = bar.push(
                button(text(i18n::t(lang, K::StageResetPan)).size(12))
                    .padding([size::S1, size::S3])
                    .on_press(Message::Stage(StageMsg::ResetPan))
                    .style(move |_, status| style::dock_button(tokens, status, true)),
            );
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

/// The camera grid: `COLUMNS` tiles per row, as many rows as the tile count
/// needs. This is the whole screen when nobody is sharing.
///
/// Cells are laid out at [`grid_cell`]: a 16:9 box sized from the space the grid
/// actually has, centred in the stage. Letting the row fill the stage's height
/// instead made a one-camera room a ~194x775 vertical band (iter-6
/// `06-stopped-grid.png`) because the cell took 1/5 of the width and all of the
/// height, and the shader then cropped the picture to that column.
fn grid_stage<'a>(tokens: Tokens, meeting: &'a Meeting) -> Element<'a, Message> {
    let tiles = meeting.tiles();
    iced::widget::Responsive::new(move |avail| {
        let rows_n = tiles.len().div_ceil(COLUMNS).max(1);
        let cell = grid_cell(avail, rows_n);
        let mut rows = column![].spacing(size::S2);

        for chunk in tiles.chunks(COLUMNS) {
            let mut line = row![].spacing(size::S2);
            for tile in chunk {
                line = line.push(grid_cell_widget(tokens, tile.clone(), cell));
            }
            // A short last row is padded with empty space of the same width so
            // the tiles above keep their size.
            for _ in chunk.len()..COLUMNS {
                line = line.push(iced::widget::Space::new().width(Length::Fixed(cell.width)));
            }
            rows = rows.push(line);
        }

        container(rows)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(size::S3)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(move |_| style::stage(tokens))
            .into()
    })
    .into()
}

/// The box one grid tile gets inside `avail`, for a grid `rows` tall.
///
/// 16:9 is the shape a camera is captured in. The width comes from `COLUMNS`;
/// the height follows from it and is only reduced (with the width, so the ratio
/// holds) when the rows cannot all fit.
fn grid_cell(avail: iced::Size, rows: usize) -> iced::Size {
    const AR: f32 = 9.0 / 16.0;
    let rows = rows.max(1);
    let inner_w = (avail.width - 2.0 * size::S3 - (COLUMNS as f32 - 1.0) * size::S2).max(1.0);
    let inner_h = (avail.height - 2.0 * size::S3 - (rows as f32 - 1.0) * size::S2).max(1.0);

    let mut w = inner_w / COLUMNS as f32;
    let mut h = w * AR;
    let max_h = inner_h / rows as f32;
    if h > max_h {
        h = max_h;
        w = h / AR;
    }
    iced::Size::new(w.max(1.0), h.max(1.0))
}

/// One grid cell at an explicit size: the frame, filling exactly that box.
fn grid_cell_widget<'a>(tokens: Tokens, tile: Tile, cell: iced::Size) -> Element<'a, Message> {
    container(shader(tile).width(Length::Fill).height(Length::Fill))
        .width(Length::Fixed(cell.width))
        .height(Length::Fixed(cell.height))
        .style(move |_| style::tile(tokens))
        .into()
}

/// One cell: the frame, filling its bounds.
///
/// `shader` lays out like any other widget, and the primitive gets the viewport
/// iced assigns it, so the tile fits its cell exactly as the image did. The
/// cover crop that `ContentFit::Cover` used to do is `tile::cover_scale`, in the
/// shader's texture coordinates.
fn tile_cell<'a>(tokens: Tokens, tile: Tile) -> Element<'a, Message> {
    container(shader(tile).width(Length::Fill).height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| style::tile(tokens))
        .into()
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

/// The floating dock. Leaving is the one control a meeting cannot do without.
/// The microphone control appears only when the media thread reported one — a
/// subscribe-only meeting (a receiver, or the budget grid) has no microphone to
/// mute, so it shows no control it cannot back. Its label and colour come from
/// the send path's own [`crate::media::MicReply`], so the button says what the
/// capture will actually do: red and "Unmute" while muted, plain and "Mute"
/// while sending, and disabled under a strict host mute the participant cannot
/// clear. The name on the left is the participant's own.
fn dock<'a>(
    tokens: Tokens,
    lang: Lang,
    meeting: &'a Meeting,
    headphones_ack: bool,
) -> Element<'a, Message> {
    let mic = match meeting.mic {
        Some(mic) => {
            let label = if !mic.control_enabled {
                K::RoomMicHostMuted
            } else if !mic.sending {
                // Down for any reason — a self-mute, or an allow-mode host mute
                // the participant may still spend — so the action is to unmute.
                K::RoomMicUnmute
            } else {
                K::RoomMicMute
            };
            let mut press = button(text(i18n::t(lang, label)).size(14))
                .padding([size::S2, size::S6])
                .style(move |_, status| style::dock_button(tokens, status, mic.sending));
            if mic.control_enabled {
                press = press.on_press(Message::ToggleMic);
            }
            Some(press)
        }
        None => None,
    };

    // The camera control, the video twin of the microphone's: present only when
    // the media thread reported a supervisor, so a build with no camera backend
    // (or a subscribe-only meeting) shows no control it cannot back. The label is
    // the action, from the supervisor's own state — F9's transitions are visible
    // here: the button offers to turn the camera on while it is `Off` or
    // `Paused`, and flips back by itself once a lost device recovers within its
    // attempt budget.
    // It is drawn neutral in both directions: a camera that is off is a choice,
    // not the warning a silent microphone is.
    let cam = meeting.camera.as_ref().map(|camera| {
        let label = if camera.is_on() {
            K::RoomCam
        } else {
            K::RoomCamOff
        };
        button(text(i18n::t(lang, label)).size(14))
            .padding([size::S2, size::S6])
            .on_press(Message::ToggleCam)
            .style(move |_, status| style::dock_button(tokens, status, true))
    });

    let leave = button(text(i18n::t(lang, K::RoomLeave)).size(14))
        .padding([size::S2, size::S6])
        .on_press(Message::LeaveMeeting)
        .style(move |_, status| style::dock_button(tokens, status, false));
    // The directive's "headset-only mode with a visible warning", made visible.
    // The shipped canceller is now AEC3, so the banner is off by default; it is
    // about the audio path the media thread actually selected, so it stands only
    // under the explicit `ZR_AEC=off`/`headset-only` opt-out (`NoCanceller`).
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

    let controls = row![mic, cam, leave]
        .spacing(size::S2)
        .align_y(Alignment::Center);

    container(
        row![
            text(&meeting.name).size(13),
            echo_off,
            iced::widget::Space::new().width(Length::Fill),
            controls
        ]
        .spacing(size::S3)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .padding(size::S2)
    .style(move |_| style::dock(tokens))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{Grid, TILE_H, TILE_W, TILES};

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
    fn the_pan_controls_stand_only_in_the_one_to_one_fit() {
        // The two ratio fits scale the whole picture, so an arrow press would be
        // a button that does nothing.
        assert!(!pan_controls(Fit::Cover));
        assert!(!pan_controls(Fit::Contain));
        assert!(pan_controls(Fit::Native1to1));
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
        let cell = grid_cell(iced::Size::new(1920.0, 1080.0), 1);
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
    fn every_grid_row_keeps_the_camera_ratio_and_fits() {
        // A full 5x5 grid and a 6-row grid (30 participants) both have to fit
        // the stage without losing the ratio or overflowing it.
        for rows in [COLUMNS, COLUMNS + 1] {
            let cell = grid_cell(iced::Size::new(1920.0, 1080.0), rows);
            assert!(
                (cell.width / cell.height - 16.0 / 9.0).abs() < 1e-3,
                "{rows} rows: {}x{} is not 16:9",
                cell.width,
                cell.height
            );
            let used = rows as f32 * cell.height + (rows as f32 - 1.0) * size::S2 + 2.0 * size::S3;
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
    fn the_echo_warning_stands_only_without_a_canceller() {
        use crate::media::AecChoice;
        // A live, un-acknowledged microphone on the explicit
        // `ZR_AEC=off`/`headset-only` opt-out: warn.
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
}
