//! Welcome: start a meeting, or join one.
//!
//! Two independent cards — the host's and the guest's — because they collect
//! different things and a mistake in one should not cost the other. The one
//! shared field is the name: both paths need it, and asking twice would be the
//! kind of duplication that drifts.
//!
//! The room-ID hint and the length check are both built from the deployment's
//! own rules (`GET /api/mode`), so the sentence under the field and what the
//! field refuses cannot disagree. The server still has the last word: this form
//! is only optimistic enough to save a round trip.

use iced::widget::{button, column, container, row, text, text_input};
use iced::{Alignment, Element, Length};

use crate::app::{App, Message};
use crate::i18n::{self, K, Lang};
use crate::screens::{frame, notice};
use crate::style;
use crate::theme::{Tokens, color, size};

/// What the welcome form holds. Two rooms and two passcodes because the two
/// cards are independent.
#[derive(Default)]
pub struct Form {
    pub name: String,
    /// The create card's room ID.
    pub room: String,
    pub passcode: String,
    /// The join card's room ID (filled from an invitation link, if there was
    /// one on the command line).
    pub join_room: String,
    pub join_passcode: String,
}

pub fn view<'a>(app: &'a App, tokens: Tokens) -> Element<'a, Message> {
    let lang = app.lang;
    let busy = app.phase.is_busy();

    let hero = column![
        // The mark at the prototype's lobby size, above the words.
        crate::ui::icons::svg_icon(crate::ui::icons::Icon::RoomLogo, 64.0),
        container(
            text(i18n::t(lang, K::WelcomeEyebrow))
                .size(12)
                .color(color(tokens.text_muted)),
        )
        .padding([size::S1, size::S3])
        .style(move |_| style::badge(tokens)),
        text(i18n::t(lang, K::WelcomeTitle)).size(30),
        text(i18n::t(lang, K::WelcomeSubtitle))
            .size(14)
            .color(color(tokens.text_muted)),
    ]
    .spacing(size::S3)
    .align_x(Alignment::Center);

    let name_field = text_input(i18n::t(lang, K::WelcomeNamePlaceholder), &app.form.name)
        .on_input(Message::WelcomeName)
        .padding(size::S3)
        .size(15)
        .style(move |_, status| style::field(tokens, status));

    let mut body = column![hero]
        .spacing(size::S5)
        .width(Length::Fill)
        .align_x(Alignment::Center);
    if let Some(card) = &app.notice {
        // The same hover rule as the floating layer: a pointer over the notice
        // pauses its 6 s auto-dismiss.
        body = body.push(
            iced::widget::MouseArea::new(notice(tokens, lang, card))
                .on_enter(Message::NoticeHover(true))
                .on_exit(Message::NoticeHover(false)),
        );
    }
    body = body.push(
        column![label(tokens, lang, K::WelcomeName), name_field]
            .spacing(size::S2)
            .width(Length::Fill),
    );
    body = body.push(
        row![create_card(app, tokens, busy), join_card(app, tokens, busy)]
            .spacing(size::S5)
            .width(Length::Fill),
    );

    // The liquid-mercury backdrop under the cards, as in the prototype. The
    // body scrolls: at 150% DPI or on a short panel the window can be shorter
    // than the two cards, and the Create & Share / Join buttons must stay
    // reachable rather than being clipped.
    let lobby = iced::widget::Stack::new()
        .width(Length::Fill)
        .height(Length::Fill)
        .push(crate::ui::mercury::mercury_layer(tokens))
        .push(
            iced::widget::scrollable(
                // The 880 px column stays centred at every window width; the
                // full-width wrapper is what carries the centring so the narrow
                // screen never pins the content to the left edge.
                container(
                    container(body)
                        .id(welcome_content_id())
                        .max_width(880.0)
                        .width(Length::Fill)
                        .padding([size::S4, size::S6]),
                )
                .width(Length::Fill)
                .center_x(Length::Fill),
            )
            .id(welcome_body_id())
            .width(Length::Fill)
            .height(Length::Fill),
        );
    frame(tokens, app, lobby)
}

/// The lobby body's scroll container, for the headless layout tests: at the
/// minimum window the two cards are taller than the viewport, and this is what
/// keeps both buttons reachable.
pub(crate) fn welcome_body_id() -> iced::widget::Id {
    iced::widget::Id::from("welcome-body")
}

/// The scrolling content inside [`welcome_body_id`], so a test can compare the
/// content's height with the viewport it scrolls in.
pub(crate) fn welcome_content_id() -> iced::widget::Id {
    iced::widget::Id::from("welcome-content")
}

fn create_card<'a>(app: &'a App, tokens: Tokens, busy: bool) -> Element<'a, Message> {
    let lang = app.lang;
    let room = text_input(i18n::t(lang, K::WelcomeRoomIdPlaceholder), &app.form.room)
        .on_input(Message::WelcomeRoom)
        .on_submit(Message::WelcomeCreate)
        .padding(size::S3)
        .size(15)
        .width(Length::Fill)
        .style(move |_, status| style::field(tokens, status));

    let random = button(text(i18n::t(lang, K::WelcomeRandom)).size(13))
        .padding([size::S3, size::S3])
        .on_press(Message::WelcomeRandom)
        .style(move |_, status| style::outlined(tokens, status));

    let hint = i18n::room_id_hint(lang, app.rules().min_len, app.rules().max_len);

    let passcode = text_input(
        i18n::t(lang, K::WelcomePasscodePlaceholder),
        &app.form.passcode,
    )
    .on_input(Message::WelcomePasscode)
    .padding(size::S3)
    .size(15)
    .style(move |_, status| style::field(tokens, status));

    card(
        tokens,
        column![
            text(i18n::t(lang, K::WelcomeCreateTitle)).size(18),
            text(i18n::t(lang, K::WelcomeCreateNote))
                .size(13)
                .color(color(tokens.text_muted)),
            label(tokens, lang, K::WelcomeRoomId),
            row![room, random]
                .spacing(size::S2)
                .align_y(Alignment::Center),
            text(hint).size(12).color(color(tokens.text_muted)),
            label(tokens, lang, K::WelcomePasscode),
            passcode,
            primary(
                tokens,
                i18n::t(lang, K::WelcomeCreateButton),
                Message::WelcomeCreate,
                !busy,
            ),
        ]
        .spacing(size::S3),
    )
}

fn join_card<'a>(app: &'a App, tokens: Tokens, busy: bool) -> Element<'a, Message> {
    let lang = app.lang;
    let room = text_input(
        i18n::t(lang, K::WelcomeRoomIdPlaceholder),
        &app.form.join_room,
    )
    .on_input(Message::WelcomeJoinRoom)
    .on_submit(Message::WelcomeJoin)
    .padding(size::S3)
    .size(15)
    .style(move |_, status| style::field(tokens, status));

    let passcode = text_input(
        i18n::t(lang, K::WelcomePasscodePlaceholder),
        &app.form.join_passcode,
    )
    .on_input(Message::WelcomeJoinPasscode)
    .on_submit(Message::WelcomeJoin)
    .padding(size::S3)
    .size(15)
    .style(move |_, status| style::field(tokens, status));

    card(
        tokens,
        column![
            text(i18n::t(lang, K::WelcomeJoinTitle)).size(18),
            text(i18n::t(lang, K::WelcomeJoinNote))
                .size(13)
                .color(color(tokens.text_muted)),
            label(tokens, lang, K::WelcomeRoomId),
            room,
            label(tokens, lang, K::WelcomePasscode),
            passcode,
            primary(
                tokens,
                i18n::t(lang, K::WelcomeJoinButton),
                Message::WelcomeJoin,
                !busy,
            ),
        ]
        .spacing(size::S3),
    )
}

// -- shared pieces ------------------------------------------------------------

fn label<'a>(tokens: Tokens, lang: Lang, key: K) -> Element<'a, Message> {
    text(i18n::t(lang, key))
        .size(13)
        .color(color(tokens.text_muted))
        .into()
}

pub(crate) fn card<'a>(
    tokens: Tokens,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    container(content)
        .width(Length::Fill)
        .padding(size::S5)
        .style(move |_| style::card(tokens))
        .into()
}

pub(crate) fn primary<'a>(
    tokens: Tokens,
    label: &'a str,
    message: Message,
    enabled: bool,
) -> Element<'a, Message> {
    button(text(label).size(15))
        .width(Length::Fill)
        .padding(size::S3)
        .on_press_maybe(enabled.then_some(message))
        .style(move |_, status| style::filled(tokens, status))
        .into()
}

pub(crate) fn secondary<'a>(
    tokens: Tokens,
    label: &'a str,
    message: Message,
) -> Element<'a, Message> {
    button(text(label).size(15))
        .width(Length::Fill)
        .padding(size::S3)
        .on_press(message)
        .style(move |_, status| style::outlined(tokens, status))
        .into()
}

/// A readable meeting ID that satisfies the strict deployment policy by
/// construction: a word (letters), a symbol, and a digit that is placed rather
/// than hoped for. This is a suggestion, not a secret: the host edits the field
/// and the server validates whatever is sent, so a plain PRNG is honest here and
/// a crypto one would be ceremony.
pub fn random_room_id() -> String {
    let words = ["Rust", "Sync", "Node", "Huddle", "Meet", "Relay"];
    let symbols = ["#", "!", "@", "%", "^", "&"];
    let mut rng = Rng::from_entropy();
    let word = words[rng.below(words.len())];
    let symbol = symbols[rng.below(symbols.len())];
    // The digit is now part of the shape, not a maybe: the alphabet the blocks
    // draw from *contains* digits, so requiring all classes without placing one
    // would satisfy the policy by luck — and fail it one run in several. This
    // string is what `the_random_id_satisfies_the_strict_policy` pins.
    let digit = DIGITS[rng.below(DIGITS.len())] as char;
    format!(
        "{word}-{}{symbol}{digit}{}",
        block(&mut rng, 3),
        block(&mut rng, 3)
    )
}

/// The glyph-safe digits, shared by the blocks and the one placed on purpose.
const DIGITS: &[u8] = b"23456789";

/// A block of ID characters. The alphabet drops glyphs that read as each other
/// (0/o, 1/l/i), so a spoken ID does not become a different one.
fn block(rng: &mut Rng, length: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    (0..length)
        .map(|_| ALPHABET[rng.below(ALPHABET.len())] as char)
        .collect()
}

/// xorshift64*, seeded from the platform's `RandomState` (which the OS seeds).
/// Not a CSPRNG and not used as one.
struct Rng(u64);

impl Rng {
    fn from_entropy() -> Self {
        use std::hash::{BuildHasher, Hasher};
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
        );
        // A zero state would make xorshift produce zeros forever.
        Self(hasher.finish() | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A value in `0..bound`, rejection-sampled so the modulo bias is not a
    /// thing a reviewer has to reason about.
    fn below(&mut self, bound: usize) -> usize {
        debug_assert!(bound > 0);
        let bound = bound as u64;
        let limit = u64::MAX - (u64::MAX % bound);
        loop {
            let value = self.next();
            if value < limit {
                return (value % bound) as usize;
            }
        }
    }
}
