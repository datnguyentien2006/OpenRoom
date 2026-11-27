//! The four screens, and the chrome they share.
//!
//! A screen is a pure function of the model: `welcome::view(app)` reads and
//! draws, and every interaction it offers is a [`crate::app::Message`] the app's
//! `update` handles. Nothing here mutates and nothing here spawns: a screen that
//! could do either would be a second place the app's state can change, and the
//! ADR's "one model, one update" would stop being true.
//!
//! The chrome is the top bar every screen carries — the deployment the client is
//! pointed at, and the two settings toggles — built once here so the screens
//! cannot drift apart in what they show about where they are talking to.

pub mod meeting;
pub mod prejoin;
pub mod share;
pub mod welcome;

use iced::widget::qr_code;
use iced::widget::{button, container, row, text};
use iced::{Alignment, Element, Length};

use crate::app::{App, Message, Notice};
use crate::style;
use crate::theme::{Tokens, color, size};

/// Which screen is on the window. Exactly one at a time, which is why it is an
/// enum and not a set of flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Welcome,
    Share,
    Prejoin,
    Meeting,
}

/// What the share screen shows. Built once when a room is created or a share is
/// opened; the QR is encoded once because encoding it is the expensive part.
pub struct Share {
    pub room: String,
    pub passcode: String,
    pub link: String,
    pub qr: Option<qr_code::Data>,
}

/// What the pre-join screen needs: which room, and the two device toggles. M1
/// has no capture device, so the toggles are the shape a device will fill in M3.
#[derive(Default)]
pub struct Prejoin {
    pub room: String,
    pub passcode: String,
    pub mic: bool,
    pub cam: bool,
}

/// The meeting. The grid and the clock that feeds it are M1's half; `live` is
/// M2's — a media thread subscribed to everyone else, whose decoded pictures
/// replace the synthetic ones once they arrive. `stats` is the newest snapshot
/// that thread published (the decode report and the governor's decision).
pub struct Meeting {
    pub grid: crate::grid::Grid,
    pub fps: crate::grid::Fps,
    pub name: String,
    /// `None` when this client holds no seat to subscribe with — a budget probe,
    /// or a screen reached without a credential — in which case the grid stays
    /// synthetic and nothing is decoded.
    pub live: Option<Live>,
    /// The microphone state, once the media thread says it publishes one. `None`
    /// on a subscribe-only meeting, so the dock shows no control it cannot back.
    pub mic: Option<crate::media::MicReply>,
    /// The camera state, once the media thread reports a supervisor. `None` when
    /// the meeting has no camera (a headless build with no source, or a
    /// subscribe-only meeting), so the dock shows no control it cannot back —
    /// the same rule the microphone follows.
    pub camera: Option<crate::media::CameraReply>,
    /// The last media snapshot, or `None` before the first arrives.
    pub stats: Option<Box<zoom_client_media::pipeline::Stats>>,
    /// The canceller the media thread selected for this meeting, parsed once from
    /// `ZR_AEC` at join. The dock reads it so the echo warning reflects the real
    /// audio path: the shipped AEC3 default and `nlms` hide it; only the
    /// explicit `off`/`headset-only` opt-out shows it.
    pub aec: crate::media::AecChoice,
    /// The UI-side measurement the render governor runs on: the frame cost and
    /// the non-media CPU. Sampled on the frame clock, so it lives with the
    /// meeting rather than only with the grid's frames.
    pub render: crate::grid::RenderSignal,
}

impl Meeting {
    /// Sample this tick's frame cost and, once per interval, step the render
    /// governor on the worse of the frame time and the non-media CPU.
    ///
    /// The media thread's own CPU (the decode governor's `load_cores`) is
    /// subtracted from the process rate before it is handed over: that CPU is
    /// already charged to the media budget (ADR-0027), and reading it as render
    /// pressure too would throttle the renderer for the decoder's cost.
    pub fn sample_render(&mut self) {
        self.render.ticked();
        let media_cores = self.stats.as_ref().map_or(0.0, |s| s.load_cores);
        if let Some((frame_ms, non_media_cores, dt)) =
            self.render.due(std::time::Instant::now(), media_cores)
        {
            self.grid.observe_render(frame_ms, non_media_cores, dt);
        }
    }
    /// The tiles to draw: decoded participant pictures once the media thread has
    /// produced any, and the synthetic grid before that (or when there is no
    /// session). A live participant with no picture yet is drawn black rather
    /// than missing, so the grid does not renumber itself mid-call. The render
    /// governor's "show fewer tiles" applies to both paths: a tile it dropped is
    /// left out, so the stage draws fewer cells rather than empty ones.
    pub fn tiles(&self) -> Vec<crate::tile::Tile> {
        let Some(live) = &self.live else {
            return self.grid.tiles();
        };
        let Ok(frames) = live.frames.lock() else {
            return self.grid.tiles();
        };
        if !frames.iter().any(|cell| cell.is_some()) {
            return self.grid.tiles();
        }
        frames
            .iter()
            .enumerate()
            .filter(|(slot, _)| self.grid.render_action(*slot).draw)
            .map(|(slot, cell)| match cell {
                Some((generation, frame)) => {
                    crate::tile::Tile::new(crate::media::live_id(slot), *generation, frame.clone())
                }
                None => crate::tile::Tile::new(
                    crate::media::live_id(slot),
                    0,
                    std::sync::Arc::new(zoom_client_media::frame::YuvFrame::black(
                        crate::grid::TILE_W,
                        crate::grid::TILE_H,
                    )),
                ),
            })
            .collect()
    }

    /// The tile count the stage currently draws.
    pub fn tile_count(&self) -> usize {
        self.tiles().len()
    }
}

/// The live media thread and the buffer of newest decoded pictures per slot.
pub struct Live {
    pub handle: crate::media::Handle,
    pub frames: crate::media::Frames,
}

/// The page: the whole window, painted with the palette's background so the
/// ink iced falls back to and the visible page agree.
pub fn page<'a>(tokens: Tokens, content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(move |_| style::page(tokens))
        .into()
}

/// The row every screen hangs from: content on the left, chrome on the right.
pub fn frame<'a>(
    tokens: Tokens,
    app: &App,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    let body = iced::widget::column![chrome(tokens, app), content.into()]
        .width(Length::Fill)
        .height(Length::Fill);
    page(tokens, body)
}

/// The top bar. It names the client, the deployment it is pointed at (a user who
/// cannot reach a meeting should be able to see *which* server this build talks
/// to), and offers the two settings toggles.
fn chrome<'a>(tokens: Tokens, app: &App) -> Element<'a, Message> {
    let title = text(crate::i18n::t(app.lang, crate::i18n::K::AppTitle)).size(18);
    let server = text(format!(
        "{}: {}",
        crate::i18n::t(app.lang, crate::i18n::K::CommonServer),
        app.server
    ))
    .size(13)
    .color(color(tokens.text_muted));

    let language = chip(tokens, tokens_language_label(app), Message::ToggleLanguage);
    let theme = chip(
        tokens,
        if app.dark { "☾" } else { "☀" },
        Message::ToggleTheme,
    );

    let bar = row![
        title,
        iced::widget::Space::new().width(Length::Fill),
        server,
        language,
        theme
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center)
    .padding([size::S3, size::S4])
    .width(Length::Fill);

    container(bar)
        .width(Length::Fill)
        .style(move |_| style::bar(tokens))
        .into()
}

fn tokens_language_label(app: &App) -> &'static str {
    // The chip shows the language you would switch *to*, not the one you are in:
    // a button labelled with its current state is the classic toggle bug.
    app.lang.toggle().tag()
}

/// A small bordered button for the chrome.
fn chip<'a>(tokens: Tokens, label: &'a str, press: Message) -> Element<'a, Message> {
    button(text(label).size(14))
        .padding([size::S1, size::S3])
        .on_press(press)
        .style(move |_, status| style::quiet(tokens, status))
        .into()
}

/// The error banner: a heading and the server's own sentence underneath,
/// because the server is the authority on why it said no. The heading is
/// already localised by whoever built the [`Notice`] — a sentence with numbers
/// in it (`err.roomIdLen`) cannot be a bare key, so the construction site fills
/// it and this function only draws the string.
pub fn notice<'a>(
    tokens: Tokens,
    lang: crate::i18n::Lang,
    notice: &Notice,
) -> Element<'a, Message> {
    let mut body = iced::widget::column![text(notice.heading.clone()).size(15)].spacing(size::S1);
    if let Some(detail) = &notice.detail {
        body = body.push(
            text(detail.clone())
                .size(13)
                .color(color(tokens.text_muted)),
        );
    }
    if notice.retryable {
        body = body.push(
            button(text(crate::i18n::t(lang, crate::i18n::K::CommonRetry)).size(13))
                .padding([size::S1, size::S3])
                .on_press(Message::DismissError)
                .style(move |_, status| style::outlined(tokens, status)),
        );
    }

    container(body)
        .padding(size::S3)
        .width(Length::Fill)
        .style(move |_| style::inset(tokens))
        .into()
}
