//! The settings overlay: the one panel where the participant's persisted
//! choices live (W2-L15).
//!
//! Drawn over the pre-join screen and the meeting alike, on the device
//! modal's Stack pattern: the same inventory rows the pre-join card shows,
//! the microphone meter the dock draws, and the three toggles the media
//! handle's shared atomics back — AEC, noise suppression, and the screen
//! encoder's hardware policy. Every control here is a Message; the model
//! (and `app::update`) is the only place state changes, and this view only
//! reads the resolved values back through the app's accessors.
//!
//! The hardware row is honest about its reach: it governs the screen
//! encoder only. The camera stays on its software simulcast encoder by the
//! W2-L12 decision, and the line under the radios says so rather than
//! letting the choice read as a camera setting. When `OPENROOM_HW_VIDEO` is set,
//! the environment note says the persisted choice is overridden on the
//! next launch — the in-session flip still applies now.

use iced::widget::{Space, button, checkbox, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length};

use openroom_client_media::device_select::{DeviceInfo, DeviceKind, DeviceSelection};

use crate::app::{App, Message};
use crate::i18n::{self, K};
use crate::settings::HwEncodeChoice;
use crate::style;
use crate::theme::{Tokens, color, size};

/// The widget Id of the settings panel, so a test can prove the overlay is
/// the element on screen (the meeting device picker's id is the precedent).
pub(crate) fn settings_id() -> iced::widget::Id {
    iced::widget::Id::from("settings-panel")
}

/// The widget Id of the settings panel's Close action.
pub(crate) fn settings_close_id() -> iced::widget::Id {
    iced::widget::Id::from("settings-close")
}

/// The settings overlay panel, centred over the screen beneath it (the
/// caller Stacks it, exactly as the meeting Stacks the device picker).
pub fn view<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    // Responsive so the 460 px panel clamps inside narrow windows: at
    // `avail.width` 390 it becomes 358, at 320 it becomes 288, always centred.
    iced::widget::Responsive::new(move |avail| panel(app, tokens, avail)).into()
}

/// The settings panel laid out for the space `avail` the overlay actually got.
fn panel<'a>(app: &'a App, tokens: Tokens, avail: iced::Size) -> Element<'a, Message> {
    let lang = app.lang;
    let width = 460.0_f32.min((avail.width - 32.0).max(0.0));
    let header = row![
        text(i18n::t(lang, K::SettingsTitle)).size(14),
        Space::new().width(Length::Fill),
        container(
            button(text(i18n::t(lang, K::CommonClose)).size(12))
                .padding([size::S1, size::S2])
                .on_press(Message::CloseSettings)
                .style(move |_, status| style::outlined(tokens, status)),
        )
        .id(settings_close_id()),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let mut body = column![
        device_section(
            tokens,
            lang,
            K::RoomDevicesMics,
            &app.devices.mics,
            DeviceKind::Mic,
            &app.mic_device,
        ),
        mic_level(tokens, lang, app.mic_level),
        device_section(
            tokens,
            lang,
            K::RoomDevicesSpeakers,
            &app.devices.speakers,
            DeviceKind::Speaker,
            &app.speaker_device,
        ),
        row![
            container(
                button(text(i18n::t(lang, K::SettingsTestSpeaker)).size(12))
                    .padding([size::S1, size::S2])
                    .on_press(Message::TestSpeaker)
                    .style(move |_, status| style::outlined(tokens, status)),
            ),
            container(
                button(text(i18n::t(lang, K::RoomSharePickerRefresh)).size(12))
                    .padding([size::S1, size::S2])
                    .on_press(Message::RefreshDevices)
                    .style(move |_, status| style::outlined(tokens, status)),
            ),
        ]
        .spacing(size::S2)
        .align_y(Alignment::Center),
        device_section(
            tokens,
            lang,
            K::RoomDevicesCameras,
            &app.devices.cameras,
            DeviceKind::Camera,
            &app.camera_device,
        ),
        toggle(
            tokens,
            lang,
            K::SettingsAec,
            app.aec_enabled(),
            Message::SetAec,
        ),
        toggle(
            tokens,
            lang,
            K::SettingsNs,
            app.ns_enabled(),
            Message::SetNs,
        ),
        hw_encode_row(tokens, lang, app),
    ]
    .spacing(size::S2)
    .width(Length::Fill);

    if crate::settings::hw_env_override_active() {
        body = body.push(
            text(i18n::t(lang, K::SettingsEnvOverride))
                .size(11)
                .color(color(tokens.danger)),
        );
    }
    if crate::media::aec_env_override_active() {
        body = body.push(
            text(i18n::t(lang, K::SettingsAecEnvOverride))
                .size(11)
                .color(color(tokens.danger)),
        );
    }
    if crate::media::ns_env_override_active() {
        body = body.push(
            text(i18n::t(lang, K::SettingsNsEnvOverride))
                .size(11)
                .color(color(tokens.danger)),
        );
    }
    body = body.push(
        text(i18n::t(lang, K::SettingsCameraNote))
            .size(11)
            .color(color(tokens.text_muted)),
    );

    let panel = container(
        column![
            header,
            scrollable(body)
                .height(Length::Fixed(420.0))
                .width(Length::Fill),
        ]
        .spacing(size::S2)
        .width(Length::Fill),
    )
    .width(Length::Fixed(width))
    .padding(size::S4)
    .style(move |_| style::inset(tokens))
    .id(settings_id());

    container(panel)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
}

/// The microphone level bar, the same lock-free meter the dock draws, fed
/// by the level the app sampled on its last tick.
fn mic_level<'a>(tokens: Tokens, lang: crate::i18n::Lang, level: f32) -> Element<'a, Message> {
    const WIDTH: f32 = 220.0;
    const HEIGHT: f32 = 6.0;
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

/// One DSP checkbox row: the switch, and the word for the feature it
/// governs (its on/off state is the switch itself).
fn toggle<'a>(
    tokens: Tokens,
    lang: crate::i18n::Lang,
    key: K,
    on: bool,
    make: fn(bool) -> Message,
) -> Element<'a, Message> {
    checkbox(on)
        .label(i18n::t(lang, key).to_string())
        .on_toggle(make)
        .style(move |_, status| style::toggle(tokens, status))
        .into()
}

/// The hardware-encode radios and their resolved-status line. The status
/// names the choice the encoder is actually running under (the live atomic
/// in a meeting, the environment-resolved persisted choice otherwise);
/// this panel deliberately does not claim a concrete backend (mf-hw or
/// vaapi) it was never told about — the screen thread logs that, next to
/// the frames it encodes.
fn hw_encode_row<'a>(tokens: Tokens, lang: crate::i18n::Lang, app: &App) -> Element<'a, Message> {
    let current = app.hw_encode();
    let mut radios = row![
        text(i18n::t(lang, K::SettingsHwEncode))
            .size(12)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center);
    for (choice, key) in [
        (HwEncodeChoice::Auto, K::SettingsAuto),
        (HwEncodeChoice::Hardware, K::SettingsGpu),
        (HwEncodeChoice::Software, K::SettingsCpu),
    ] {
        radios = radios.push(
            button(text(i18n::t(lang, key)).size(12))
                .padding([size::S1, size::S3])
                .on_press(Message::SetHwEncode(choice))
                .style(move |_, status| style::segment(tokens, status, current == choice)),
        );
    }
    let status = i18n::fill(
        i18n::t(lang, K::SettingsHwStatus),
        &[("choice", i18n::t(lang, hw_choice_key(current)).to_string())],
    );
    column![
        radios,
        text(status).size(11).color(color(tokens.text_muted))
    ]
    .spacing(size::S1)
    .width(Length::Fill)
    .into()
}

/// One interactive device section, mirroring the meeting device picker's
/// shape (`device_section` in screens/meeting.rs): a heading, the
/// always-first OS-default row, and one button per inventoried device.
/// Every row emits the same Pick* message the lobby/meeting pickers send,
/// so switching here hot-swaps through the existing seams and persists via
/// `pick_device`.
fn device_section<'a>(
    tokens: Tokens,
    lang: crate::i18n::Lang,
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
        DeviceSelection::Default,
        current.is_default(),
    ));
    for dev in list {
        col = col.push(device_row(
            tokens,
            dev.label.clone(),
            kind,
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

/// One device row: a full-width button naming its device, check-marked
/// when it is the current pick.
fn device_row<'a>(
    tokens: Tokens,
    label: String,
    kind: DeviceKind,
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

/// The word for one hardware-encode choice, shared by its radio and its
/// status line.
fn hw_choice_key(choice: HwEncodeChoice) -> K {
    match choice {
        HwEncodeChoice::Auto => K::SettingsAuto,
        HwEncodeChoice::Hardware => K::SettingsGpu,
        HwEncodeChoice::Software => K::SettingsCpu,
    }
}
