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
//! JSON.

use iced::widget::{button, column, container, row, shader, text};
use iced::{Alignment, Element, Length};

use crate::app::{App, Message};
use crate::i18n::{self, K, Lang};
use crate::screens::Meeting;
use crate::screens::frame;
use crate::style;
use crate::theme::{Tokens, color, size};
use crate::tile::Tile;

/// Columns in the grid. 25 tiles is 5×5, so the shape is square and every tile
/// is the same size — a ragged last row would make one tile's cost different
/// from its neighbours' and blur the measurement.
const COLUMNS: usize = 5;

pub fn view<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;

    let Some(meeting) = &app.meeting else {
        // The screen is only selected once a meeting exists; this is the honest
        // empty state rather than a panic.
        return frame(tokens, app, text(i18n::t(lang, K::GridTitle)).size(16));
    };

    let live = meeting.live.is_some();
    let mut header = column![
        text(i18n::t(lang, K::RoomStage))
            .size(12)
            .color(color(tokens.text_muted)),
        text(i18n::t(
            lang,
            if live { K::GridLiveTitle } else { K::GridTitle }
        ))
        .size(22),
        text(i18n::t(
            lang,
            if live { K::GridLiveNote } else { K::GridNote }
        ))
        .size(12)
        .color(color(tokens.text_muted)),
        text(stats(meeting))
            .size(12)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S2);
    // The decode report is the milestone's own number, shown where the load is
    // produced rather than only in a log.
    if let Some(snapshot) = &meeting.stats {
        header = header.push(
            text(format!("{}", snapshot.report))
                .size(11)
                .color(color(tokens.text_muted)),
        );
    }
    // The camera's own state, on the screen the meeting is measured on and not
    // only in the log (F9). A recovering device also shows its loss and retry
    // counters, which is what makes "it recovered" a fact on the screen rather
    // than a guess from a button that flipped back.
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
        header = header.push(text(line).size(12).color(color(tokens.text_muted)));
        // The reason the device is down, not only that it is: a camera held by
        // another application otherwise looks like a dead toggle. The line is
        // gated on `is_recovering()` (Lost/Retrying), so it appears on a failed
        // open and disappears as soon as the camera is Running or Off; the
        // supervisor itself clears `last_error` only when a frame flows.
        if camera.is_recovering()
            && let Some(reason) = camera.last_error.as_deref()
        {
            header = header.push(
                text(i18n::fill(
                    i18n::t(lang, K::RoomCamError),
                    &[("reason", reason.to_string())],
                ))
                .size(12)
                .color(color(tokens.danger)),
            );
        }
    }

    let body = column![
        header,
        stage(tokens, meeting),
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

/// The stage: `COLUMNS` tiles per row, as many rows as the tile count needs.
fn stage<'a>(tokens: Tokens, meeting: &'a Meeting) -> Element<'a, Message> {
    let tiles = meeting.tiles();
    let mut rows = column![]
        .spacing(size::S2)
        .width(Length::Fill)
        .height(Length::Fill);

    for chunk in tiles.chunks(COLUMNS) {
        let mut line = row![]
            .spacing(size::S2)
            .width(Length::Fill)
            .height(Length::Fill);
        for tile in chunk {
            line = line.push(tile_cell(tokens, tile.clone()));
        }
        // A short last row (only possible if TILES stops being square) is padded
        // with empty space so the tiles above keep their size.
        for _ in chunk.len()..COLUMNS {
            line = line.push(iced::widget::Space::new().width(Length::Fill));
        }
        rows = rows.push(line);
    }

    container(rows)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(size::S3)
        .style(move |_| style::stage(tokens))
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
    // here as a button that flips back from "Start" once a lost device recovers.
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
