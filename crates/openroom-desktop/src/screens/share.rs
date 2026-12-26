//! Share: what the host sees the moment their room exists.
//!
//! The room ID is the host's, shown exactly as the server stored it — copied,
//! never retyped. The invitation link carries the ID and the passcode in the
//! URL *fragment* (`link.rs`), which browsers never send to a server, so the
//! passcode stays out of request logs while a QR scan still fills both fields.
//!
//! One copy button per thing, and the label is the feedback: pressing it says
//! "Copied" for two seconds. There is no toast to miss.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Element, Length};

use crate::app::{App, CopyKind, Message};
use crate::i18n::{self, K, Lang};
use crate::screens::frame;
use crate::screens::welcome::{card, primary, secondary};
use crate::style;
use crate::theme::{Tokens, color, size};

pub fn view<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;

    let Some(share) = &app.share else {
        // The screen is only selected while a share exists; this is the honest
        // empty state rather than a panic.
        return frame(tokens, app, text(i18n::t(lang, K::ShareTitle)).size(16));
    };

    let hero = column![
        text(i18n::t(lang, K::ShareEyebrow))
            .size(12)
            .color(color(tokens.text_muted)),
        text(i18n::t(lang, K::ShareTitle)).size(28),
        text(i18n::t(lang, K::ShareSubtitle))
            .size(14)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S3)
    .align_x(Alignment::Center);

    let mut credentials =
        column![text(i18n::t(lang, K::ShareCredsTitle)).size(18)].spacing(size::S3);
    credentials = credentials.push(credential(
        app,
        tokens,
        lang,
        K::ShareRoomId,
        &share.room,
        CopyKind::Room,
    ));
    if !share.passcode.is_empty() {
        credentials = credentials.push(credential(
            app,
            tokens,
            lang,
            K::SharePasscode,
            &share.passcode,
            CopyKind::Passcode,
        ));
    }
    credentials = credentials.push(credential(
        app,
        tokens,
        lang,
        K::ShareLink,
        &share.link,
        CopyKind::Link,
    ));
    credentials = credentials.push(
        text(i18n::t(lang, K::ShareLinkNote))
            .size(12)
            .color(color(tokens.text_muted)),
    );
    credentials = credentials.push(
        row![
            primary(
                tokens,
                i18n::t(lang, K::ShareEnter),
                Message::ShareEnter,
                true
            ),
            secondary(tokens, i18n::t(lang, K::ShareDone), Message::ShareDone),
        ]
        .spacing(size::S3),
    );

    let qr: Element<'a, Message> = match &share.qr {
        Some(data) => iced::widget::qr_code(data)
            .total_size(200.0)
            .style(move |_| style::qr(tokens))
            .into(),
        // Encoding fails only when the link is larger than any QR version can
        // hold; the screen then shows the link without a code, not a wrong one.
        None => text(i18n::t(lang, K::ShareLinkNote))
            .size(12)
            .color(color(tokens.text_muted))
            .into(),
    };

    let qr_card = card(
        tokens,
        column![
            text(i18n::t(lang, K::ShareQrTitle)).size(18),
            qr,
            text(i18n::t(lang, K::ShareQrNote))
                .size(12)
                .color(color(tokens.text_muted)),
        ]
        .spacing(size::S3)
        .align_x(Alignment::Center),
    );

    let body = column![
        hero,
        row![card(tokens, credentials), qr_card].spacing(size::S5)
    ]
    .spacing(size::S5)
    .align_x(Alignment::Center);

    frame(
        tokens,
        app,
        // The 880 px content column is centred in the full window width.
        container(
            container(body)
                .max_width(880.0)
                .width(Length::Fill)
                .padding([size::S4, size::S6]),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill),
    )
}

/// One copyable value: a small label, the value, and the button whose label *is*
/// the copy feedback.
fn credential<'a>(
    app: &'a App,
    tokens: Tokens,
    lang: Lang,
    label_key: K,
    value: &'a str,
    kind: CopyKind,
) -> Element<'a, Message> {
    let copied = app.copy.as_ref().map(|(k, _)| *k) == Some(kind);
    let copy_label = if copied {
        i18n::t(lang, K::ShareCopied)
    } else {
        i18n::t(lang, K::ShareCopy)
    };

    let copy = button(text(copy_label).size(12))
        .padding([size::S1, size::S3])
        .on_press(Message::ShareCopy(kind))
        .style(move |_, status| style::quiet(tokens, status));

    container(
        row![
            column![
                text(i18n::t(lang, label_key))
                    .size(11)
                    .color(color(tokens.text_muted)),
                text(value).size(14),
            ]
            .spacing(size::S1)
            .width(Length::Fill),
            copy,
        ]
        .spacing(size::S3)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .padding(size::S3)
    .width(Length::Fill)
    .style(move |_| style::inset(tokens))
    .into()
}
