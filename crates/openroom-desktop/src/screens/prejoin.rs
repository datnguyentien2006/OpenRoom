//! Pre-join: the step between "I want to be in that meeting" and being in it.
//!
//! This screen runs a **real local preview** while the user sits on it. The
//! lobby's own thread (`crate::lobby`) opens the camera and the microphone on
//! the machine, the newest camera frame is drawn mirrored in the preview well,
//! and the microphone's level falls under it. Nothing here touches the network —
//! the room only exists after **Join** — and the lobby's devices are released
//! before the meeting's media thread opens them, so the camera is never asked
//! for twice at once.
//!
//! The microphone and camera toggles choose the state the meeting starts in, and
//! the three picks (microphone, speaker, camera) are remembered and handed to the
//! meeting. Every control sends a command to the lobby's thread rather than
//! drawing a state the thread was never told about: a switch that fell back to
//! the system default reports it, and the preview is the camera's own last frame.
//!
//! The join itself happens here rather than on the meeting's socket, so a wrong
//! passcode or a locked room is answered with this form still on screen — and the
//! preview keeps running, because the devices are not released until the meeting
//! actually starts.

use std::sync::Arc;

use iced::widget::{
    Space, Stack, button, checkbox, column, container, row, scrollable, shader, text,
};
use iced::{Alignment, Element, Length};

use openroom_client_media::camera_supervisor::CameraState;
use openroom_client_media::device_select::{DeviceInfo, DeviceSelection};

use crate::app::{App, Message};
use crate::i18n::{self, K, Lang};
use crate::lobby;
use crate::screens::meeting;
use crate::screens::settings;
use crate::screens::welcome::{card, primary, secondary};
use crate::screens::{frame, notice};
use crate::style;
use crate::theme::{Tokens, color, size};
use crate::tile::Tile;

/// The shader texture id of the lobby's preview tile. Distinct from the
/// meeting's own ids (`screens::LOCAL_STAGE_ID` / `LOCAL_CAMERA_ID`) so the
/// preview's texture slot never collides with a meeting's after the handoff.
const PREVIEW_ID: u64 = 1 << 43;

/// The preview well's height, in logical pixels: the camera's own 16:9 at the
/// column's width is taller than this, so the well is a landscape frame that
/// leaves room for the controls under it on a laptop screen.
const WELL_HEIGHT: f32 = 240.0;

/// The `widget::Id` of the Pre-Join primary action. A test measures the box the
/// button itself draws in, so "the Join control is on screen" is a claim about
/// the control rather than about a label inside it.
pub(crate) fn join_button_id() -> iced::widget::Id {
    iced::widget::Id::from("prejoin-join")
}

/// The `widget::Id` of the Pre-Join back action.
pub(crate) fn back_button_id() -> iced::widget::Id {
    iced::widget::Id::from("prejoin-back")
}

pub fn view<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;

    // The window opens at 980x640, but the lobby's own content — the hero, the
    // room, the preview, the meter and the device card — is already taller than
    // that before a device is picked or a banner is shown. The body therefore
    // scrolls and the action bar is pinned under it, so the Join control can
    // never be pushed off the bottom of a short window: the operator's first bug
    // on this screen was having to resize the window before they could find it.
    let page = frame(
        tokens,
        app,
        container(
            column![
                scrollable(body(app, tokens)).height(Length::Fill),
                actions(app, tokens),
            ]
            .spacing(size::S4)
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .max_width(620.0)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding([size::S4, size::S6]),
    );

    // The device modal is shared with the meeting: the same inventory, rows and
    // picks, drawn over this screen while it is open.
    if app.devices_open {
        Stack::new()
            .push(page)
            .push(meeting::device_picker(tokens, lang, app))
            .into()
    } else if app.settings_open {
        // The settings overlay shares the Stack pattern: drawn over this
        // screen while it is open, and mutually exclusive with the device
        // modal above (opening either closes the other in the app).
        Stack::new()
            .push(page)
            .push(settings::view(app, tokens))
            .into()
    } else {
        page
    }
}

/// The lobby body: the room, the live preview, the meter and the device card, as
/// one column the screen scrolls when the window is shorter than the content.
/// The action bar is separate and pinned below it — see [`actions`] — so the two
/// can never trade places and push Join off screen.
pub(crate) fn body<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    let prejoin = &app.prejoin;

    let hero = column![
        text(i18n::t(lang, K::PrejoinTitle)).size(28),
        text(i18n::t(lang, K::PrejoinNote))
            .size(13)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S3)
    .align_x(Alignment::Center);

    let room = container(
        row![
            text(i18n::t(lang, K::PrejoinRoomLabel))
                .size(12)
                .color(color(tokens.text_muted)),
            text(prejoin.room.as_str()).size(16),
        ]
        .spacing(size::S3)
        .align_y(Alignment::Center),
    )
    .padding(size::S3)
    .width(Length::Fill)
    .style(move |_| style::inset(tokens));

    let controls = card(
        tokens,
        column![
            text(i18n::t(lang, K::PrejoinDevices)).size(18),
            device(
                tokens,
                lang,
                K::PrejoinMic,
                prejoin.mic,
                Message::PrejoinMic
            ),
            device(
                tokens,
                lang,
                K::PrejoinCamera,
                prejoin.cam,
                Message::PrejoinCam
            ),
            picks(app, tokens),
            row![
                secondary(
                    tokens,
                    i18n::t(lang, K::RoomDevicesButton),
                    Message::ToggleDevices
                ),
                secondary(
                    tokens,
                    i18n::t(lang, K::SettingsButton),
                    Message::ToggleSettings
                ),
                test_speaker_button(tokens, lang),
            ]
            .spacing(size::S3)
            .align_y(Alignment::Center),
            speaker_status(app, tokens),
        ]
        .spacing(size::S3),
    );

    let mut body = column![hero].spacing(size::S5).align_x(Alignment::Center);
    if let Some(banner) = &app.notice {
        body = body.push(notice(tokens, lang, banner));
    }
    body = body.push(room);
    body = body.push(preview_well(app, tokens));
    body = body.push(mic_meter(tokens, app.mic_level, lang, app.prejoin.mic));
    body = body.push(controls);
    body.width(Length::Fill).into()
}

/// The action bar, pinned under the scrollable body: Back always returns to the
/// welcome screen and Join enters the room. The buttons keep `welcome`'s own
/// styles; the containers that wrap them carry the test ids, so a test measures
/// the exact box each control draws in.
pub(crate) fn actions<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    let busy = app.phase.is_busy();
    let join_label = if busy {
        i18n::t(lang, K::PrejoinJoining)
    } else {
        i18n::t(lang, K::PrejoinJoin)
    };

    container(
        row![
            container(secondary(
                tokens,
                i18n::t(lang, K::CommonBack),
                Message::PrejoinBack
            ))
            .id(back_button_id())
            .width(Length::Fill),
            container(primary(tokens, join_label, Message::PrejoinJoin, !busy))
                .id(join_button_id())
                .width(Length::Fill),
        ]
        .spacing(size::S3),
    )
    .width(Length::Fill)
    .padding([size::S4, 0.0])
    .style(move |_| style::bar(tokens))
    .into()
}

/// The preview well: the heading, the camera's own last frame (mirrored, as the
/// meeting draws a self-view), and the line a camera that has gone away draws.
fn preview_well<'a>(app: &App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    let content: Element<'a, Message> = match app.lobby.as_ref().and_then(preview_tile) {
        Some(tile) => shader(tile).width(Length::Fill).height(Length::Fill).into(),
        // No picture: with the camera off (or a build with no backend) the well
        // says so; with the camera on it is about to open, so the well is empty.
        None if !app.prejoin.cam => container(
            text(i18n::t(lang, K::PrejoinCameraOff))
                .size(13)
                .color(color(tokens.text_muted)),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into(),
        None => Space::new().width(Length::Fill).height(Length::Fill).into(),
    };

    let mut well = column![
        text(i18n::t(lang, K::PrejoinPreview))
            .size(12)
            .color(color(tokens.text_muted)),
        container(content)
            .width(Length::Fill)
            .height(Length::Fixed(WELL_HEIGHT))
            .style(move |_| style::stage(tokens)),
    ]
    .spacing(size::S1)
    .width(Length::Fill);

    if camera_lost(app.lobby_camera) {
        well = well.push(
            text(i18n::t(lang, K::PrejoinCameraLost))
                .size(12)
                .color(color(tokens.danger)),
        );
    }
    well.into()
}

/// The microphone level, under the preview: the same lock-free bar the meeting's
/// dock draws, sized for the lobby's wider column and named by the toggle's own
/// word. A microphone that is off draws an empty bar — the meeting will send
/// nothing — so the meter never claims a level the room will not hear.
fn mic_meter<'a>(tokens: Tokens, level: f32, lang: Lang, mic_on: bool) -> Element<'a, Message> {
    const WIDTH: f32 = 220.0;
    const HEIGHT: f32 = 6.0;
    let level = if mic_on { level } else { 0.0 };
    let fill = WIDTH * level.clamp(0.0, 1.0);
    row![
        text(i18n::t(lang, K::PrejoinMic))
            .size(12)
            .color(color(tokens.text_muted)),
        container(
            row![
                container(Space::new().height(Length::Fill))
                    .width(Length::Fixed(fill))
                    .style(move |_| style::meter_fill(tokens)),
                Space::new().width(Length::Fill),
            ]
            .height(Length::Fill),
        )
        .width(Length::Fixed(WIDTH))
        .height(Length::Fixed(HEIGHT))
        .style(move |_| style::meter_track(tokens)),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .into()
}

/// The newest frame the lobby published, as a mirrored tile. `None` until the
/// first frame arrives (a camera still opening), or when no preview is running.
fn preview_tile(lobby: &lobby::Handle) -> Option<Tile> {
    let slot = lobby.camera_preview();
    let held = slot.lock().ok()?;
    let preview = held.as_ref()?;
    Some(Tile::new(PREVIEW_ID, preview.generation, Arc::clone(&preview.frame)).with_mirror(true))
}

/// Whether a camera state is one the user should be told about: the supervisor
/// is out of a device and working to get it back. `Off`/`Opening`/`Running` are
/// the ordinary states the picture already shows.
fn camera_lost(state: Option<CameraState>) -> bool {
    matches!(
        state,
        Some(CameraState::Lost | CameraState::Retrying | CameraState::Paused)
    )
}

/// The three picks, each named by the row the device modal would tick. The name
/// is the pick's own id resolved against the last inventory, so a device that has
/// gone away still reads as itself rather than as the default.
fn picks<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    column![
        pick_row(
            tokens,
            lang,
            K::RoomDevicesMics,
            &app.mic_device,
            &app.devices.mics
        ),
        pick_row(
            tokens,
            lang,
            K::RoomDevicesSpeakers,
            &app.speaker_device,
            &app.devices.speakers
        ),
        pick_row(
            tokens,
            lang,
            K::RoomDevicesCameras,
            &app.camera_device,
            &app.devices.cameras
        ),
    ]
    .spacing(size::S1)
    .width(Length::Fill)
    .into()
}

pub(crate) fn pick_row<'a>(
    tokens: Tokens,
    lang: Lang,
    heading: K,
    current: &DeviceSelection,
    list: &[DeviceInfo],
) -> Element<'a, Message> {
    row![
        text(i18n::t(lang, heading))
            .size(12)
            .color(color(tokens.text_muted))
            .width(Length::Fixed(96.0)),
        text(device_name(lang, current, list)).size(13),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .into()
}

/// The current pick's label, in the meeting's language: the system default, or
/// the device's own label from the inventory (its id when the device is gone).
fn device_name(lang: Lang, current: &DeviceSelection, list: &[DeviceInfo]) -> String {
    match current {
        DeviceSelection::Default => i18n::t(lang, K::RoomDevicesDefault).to_string(),
        DeviceSelection::Specific(id) => list
            .iter()
            .find(|device| &device.id == id)
            .map(|device| device.label.clone())
            .unwrap_or_else(|| id.to_string()),
    }
}

fn test_speaker_button<'a>(tokens: Tokens, lang: Lang) -> Element<'a, Message> {
    button(text(i18n::t(lang, K::PrejoinTestSpeaker)).size(12))
        .padding([size::S1, size::S2])
        .on_press(Message::TestSpeaker)
        .style(move |_, status| style::outlined(tokens, status))
        .into()
}

/// The speaker test's last answer, or an empty row before it is pressed.
fn speaker_status<'a>(app: &App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    match app.lobby_speaker {
        Some(lobby::SpeakerTest::Played) => text(i18n::t(lang, K::PrejoinSpeakerPlayed))
            .size(12)
            .color(color(tokens.text_muted))
            .into(),
        Some(lobby::SpeakerTest::Unavailable) => text(i18n::t(lang, K::PrejoinSpeakerUnavailable))
            .size(12)
            .color(color(tokens.danger))
            .into(),
        None => Space::new().height(Length::Fixed(0.0)).into(),
    }
}

/// A device toggle: the switch plus the word for its current state, so the
/// state is readable without a colour legend.
fn device<'a>(
    tokens: Tokens,
    lang: Lang,
    key: K,
    on: bool,
    make: fn(bool) -> Message,
) -> Element<'a, Message> {
    let state = i18n::t(lang, if on { K::CommonOn } else { K::CommonOff });
    checkbox(on)
        .label(format!("{}: {state}", i18n::t(lang, key)))
        .on_toggle(make)
        .style(move |_, status| style::toggle(tokens, status))
        .into()
}
