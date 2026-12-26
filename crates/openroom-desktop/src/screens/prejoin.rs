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
use crate::screens::{frame, notice_layer};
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

/// The height the pinned action bar occupies at the foot of the lobby: its own
/// padded row, reserved as empty space at the end of the scrolling body so the
/// floating bar never hides the last content row it draws over.
const ACTION_CLEARANCE: f32 = 96.0;

/// The `widget::Id` of the Pre-Join body's scroll viewport, so a test can prove
/// the pinned Join bar is drawn below it rather than inside it.
pub(crate) fn body_scroll_id() -> iced::widget::Id {
    iced::widget::Id::from("prejoin-body")
}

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

    // The window opens at 1180x820, but the lobby's own content - the hero, the
    // preview, the meter and the device card - is already taller than a short
    // window before a device is picked or a banner is shown. The body scrolls,
    // and the action bar is *its own bottom-anchored layer* rather than a row of
    // the same column: a Fill scrollable and the bar in one column made the
    // bar's box depend on the scrollable's resolved height, and a bar that
    // shares the scrollable's layout path is one clip or one hit-test viewport
    // away from being unreachable. As a Stack layer its box is its own, at
    // every window size.
    let scrolled: Element<'a, Message> = scrollable(
        column![
            body(app, tokens),
            // Room for the floating bar under the last row of the body, so the
            // bar never hides content it draws over. It scrolls with the
            // content, which is the point.
            Space::new().height(Length::Fixed(ACTION_CLEARANCE)),
        ]
        .width(Length::Fill),
    )
    .id(body_scroll_id())
    .height(Length::Fill)
    .into();

    let lobby: Element<'a, Message> = Stack::new()
        .width(Length::Fill)
        .height(Length::Fill)
        // The liquid-mercury backdrop is the base layer, under the content:
        // it is a decorative canvas that never takes an event (its program
        // returns `None` for every one), so nothing above it can be blocked.
        .push(crate::ui::mercury::mercury_layer(tokens))
        .push(
            // The 980 px column stays centred at every window width: the
            // full-width wrapper carries the centring so narrow windows do not
            // pin the content to the left edge.
            container(
                container(scrolled)
                    .max_width(980.0)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding([size::S4, size::S6]),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill),
        )
        .push(
            container(
                container(actions(app, tokens))
                    .max_width(980.0)
                    .width(Length::Fill)
                    // The same 980 cap and 32 px side padding as the body
                    // above it, so the bar lines up with the content column at
                    // every window size.
                    .padding([0.0, size::S6]),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(iced::alignment::Vertical::Bottom),
        )
        .into();
    let page = frame(tokens, app, lobby);

    // The notice, the device modal and the settings overlay are layers over
    // the page, in that order: an error floats at the top right instead of
    // pushing the lobby, and a modal still owns the screen above it.
    let mut layers = Stack::new()
        .width(Length::Fill)
        .height(Length::Fill)
        .push(page);
    if let Some(banner) = &app.notice {
        layers = layers.push(notice_layer(tokens, lang, banner));
    }
    // The device modal is shared with the meeting: the same inventory, rows and
    // picks, drawn over this screen while it is open.
    if app.devices_open {
        layers = layers.push(meeting::device_picker(tokens, lang, app));
    } else if app.settings_open {
        // The settings overlay shares the Stack pattern, mutually exclusive
        // with the device modal (opening either closes the other in the app).
        layers = layers.push(settings::view(app, tokens));
    }
    layers.into()
}

/// The lobby body: the hero, then the prototype's two-column lobby - the live
/// preview with its floating controls and meter on the left (1.25fr), the room
/// and device panel on the right (0.85fr) - as one column the screen scrolls
/// when the window is shorter than the content. The action bar is separate and
/// pinned below it - see [`actions`] - so the two can never trade places and
/// push Join off screen.
pub(crate) fn body<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    let prejoin = &app.prejoin;

    let hero = column![
        text(i18n::t(lang, K::PrejoinTitle)).size(28),
        text(i18n::t(lang, K::PrejoinNote))
            .size(13)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S2)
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
            ]
            .spacing(size::S3)
            .align_y(Alignment::Center),
            test_speaker_button(tokens, lang),
            speaker_status(app, tokens),
        ]
        .spacing(size::S3),
    );

    let panel = column![
        text(i18n::t(lang, K::PrejoinReady))
            .size(12)
            .color(color(tokens.text_muted)),
        room,
        controls,
    ]
    .spacing(size::S3)
    .width(Length::Fill);

    let left = column![
        preview_well(app, tokens),
        mic_meter(tokens, app.mic_level, lang, app.prejoin.mic),
    ]
    .spacing(size::S2)
    .width(Length::Fill);

    let mut body = column![hero].spacing(size::S5).align_x(Alignment::Center);
    // 25 : 17 is the prototype's 1.25fr : 0.85fr.
    body = body.push(
        row![
            left.width(Length::FillPortion(25)),
            panel.width(Length::FillPortion(17)),
        ]
        .spacing(size::S5)
        .width(Length::Fill),
    );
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
/// meeting draws a self-view), the avatar disc and line a camera that is off
/// draws, and the floating control pill over its bottom edge.
fn preview_well<'a>(app: &App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    // Whether this build has a camera source at all. A build without one (and
    // without a synthetic/fault override) never claims the camera is on: the
    // well says so in the current language and the toggle is disabled.
    let cam_available = crate::camera::backend_available();
    let cam_on = app.prejoin.cam && cam_available;
    let initials_text = initials(&app.form.name);
    let content: Element<'a, Message> = match app.lobby.as_ref().and_then(preview_tile) {
        Some(tile) => shader(tile).width(Length::Fill).height(Length::Fill).into(),
        // No picture: a build with no camera backend says so over the avatar
        // disc rather than showing a blank white well; with a backend but the
        // camera off it says camera off; with the camera on it is about to
        // open, so the well stays empty.
        None if !cam_available => avatar_placeholder(
            tokens,
            &initials_text,
            i18n::t(lang, K::PrejoinCamUnavailable).to_string(),
        ),
        None if !app.prejoin.cam => avatar_placeholder(
            tokens,
            &initials_text,
            i18n::t(lang, K::PrejoinCameraOff).to_string(),
        ),
        None => Space::new().width(Length::Fill).height(Length::Fill).into(),
    };

    // The floating controls: the two device toggles in the prototype's
    // `.preview-controls` glass pill, over the bottom of the well.
    let floating = container(
        row![
            device(
                tokens,
                lang,
                K::PrejoinMic,
                app.prejoin.mic,
                true,
                Message::PrejoinMic
            ),
            device(
                tokens,
                lang,
                K::PrejoinCamera,
                cam_on,
                cam_available,
                Message::PrejoinCam
            ),
        ]
        .spacing(size::S2)
        .align_y(Alignment::Center),
    )
    .padding([size::S1, size::S2])
    .style(move |_| style::glass_pill(tokens));

    let well = Stack::new()
        .width(Length::Fill)
        .height(Length::Fixed(WELL_HEIGHT))
        .push(
            container(content)
                .width(Length::Fill)
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill)
                .style(move |_| style::stage(tokens)),
        )
        .push(
            container(floating)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(size::S2)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(iced::alignment::Vertical::Bottom),
        );

    let mut column = column![
        text(i18n::t(lang, K::PrejoinPreview))
            .size(12)
            .color(color(tokens.text_muted)),
        well,
    ]
    .spacing(size::S1)
    .width(Length::Fill);

    if camera_lost(app.lobby_camera) {
        column = column.push(
            text(i18n::t(lang, K::PrejoinCameraLost))
                .size(12)
                .color(color(tokens.danger)),
        );
    }
    column.into()
}

/// The preview well's no-picture face: the avatar disc with a one-line reason
/// beneath it (camera off, or no camera backend in this build). Owns its text
/// so the returned element does not borrow the caller's app.
fn avatar_placeholder<'a>(tokens: Tokens, initials: &str, label: String) -> Element<'a, Message> {
    column![
        container(
            text(initials.to_string())
                .size(30)
                .color(color(tokens.text)),
        )
        .width(Length::Fixed(96.0))
        .height(Length::Fixed(96.0))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_| style::tile_avatar(tokens)),
        text(label).size(13).color(color(tokens.text_muted)),
    ]
    .spacing(size::S2)
    .align_x(Alignment::Center)
    .into()
}

/// The first letters of the display name's first two words, for the avatar
/// disc. Empty stays empty: no invented letter for someone who has not typed a
/// name.
fn initials(name: &str) -> String {
    name.split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().next())
        .flat_map(char::to_uppercase)
        .collect()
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
/// state is readable without a colour legend. `enabled` false draws it inert:
/// a build with no camera backend must not offer a switch that cannot work or
/// claim the camera is on.
fn device<'a>(
    tokens: Tokens,
    lang: Lang,
    key: K,
    on: bool,
    enabled: bool,
    make: fn(bool) -> Message,
) -> Element<'a, Message> {
    let state = i18n::t(lang, if on { K::CommonOn } else { K::CommonOff });
    let mut control = checkbox(on)
        .label(format!("{}: {state}", i18n::t(lang, key)))
        .style(move |_, status| style::toggle(tokens, status));
    if enabled {
        control = control.on_toggle(make);
    }
    control.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_avatar_disc_shows_the_first_letters_of_the_name() {
        assert_eq!(initials("Minh Anh"), "MA");
        assert_eq!(initials("an"), "A");
        // More than two words keeps the first two, as a monogram does.
        assert_eq!(initials("Nguyen  Van   An"), "NV");
        // A name that has not been typed yet invents no letter.
        assert_eq!(initials(""), "");
        assert_eq!(initials("   "), "");
        // Non-ASCII names keep their own first letters, uppercased.
        assert_eq!(initials("đức anh"), "ĐA");
    }
}
