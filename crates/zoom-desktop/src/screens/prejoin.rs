//! Pre-join: the step between "I want to be in that meeting" and being in it.
//!
//! In the browser this screen runs a real preview. In M1 there is no capture
//! device at all, so the two toggles record intent — they are what M3 will wire
//! a camera and a microphone to — and each one says, underneath, that it is not
//! connected to anything yet. A toggle that quietly did nothing would be the
//! kind of fake the plan forbids.
//!
//! The join itself happens here rather than on the meeting's socket, so a wrong
//! passcode or a locked room is answered with this form still on screen.

use iced::widget::{checkbox, column, container, row, text};
use iced::{Alignment, Element, Length};

use crate::app::{App, Message};
use crate::i18n::{self, K, Lang};
use crate::screens::welcome::{card, primary, secondary};
use crate::screens::{frame, notice};
use crate::style;
use crate::theme::{Tokens, color, size};

pub fn view<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    let busy = app.phase.is_busy();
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

    let join_label = if busy {
        i18n::t(lang, K::PrejoinJoining)
    } else {
        i18n::t(lang, K::PrejoinJoin)
    };

    let devices = card(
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
            unavailable(tokens, lang, K::PrejoinMicUnavailable),
            device(
                tokens,
                lang,
                K::PrejoinCamera,
                prejoin.cam,
                Message::PrejoinCam
            ),
            unavailable(tokens, lang, K::PrejoinCamUnavailable),
            row![
                secondary(tokens, i18n::t(lang, K::CommonBack), Message::PrejoinBack),
                primary(tokens, join_label, Message::PrejoinJoin, !busy),
            ]
            .spacing(size::S3),
        ]
        .spacing(size::S3),
    );

    let mut body = column![hero].spacing(size::S5).align_x(Alignment::Center);
    if let Some(banner) = &app.notice {
        body = body.push(notice(tokens, lang, banner));
    }
    body = body.push(room);
    body = body.push(devices);

    frame(
        tokens,
        app,
        container(body)
            .max_width(620.0)
            .padding([size::S4, size::S6]),
    )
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

/// The line under a toggle saying what is not there yet.
fn unavailable<'a>(tokens: Tokens, lang: Lang, key: K) -> Element<'a, Message> {
    text(i18n::t(lang, key))
        .size(12)
        .color(color(tokens.text_muted))
        .into()
}
