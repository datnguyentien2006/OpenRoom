//! The Zoom Rust desktop application.
//!
//! iced's Model-Update-View: [`App`] is the model, [`update`] the only place it
//! changes, [`view`] a pure function of it. This file is the shell — in M1 it
//! grows the welcome / share / pre-join screens and the 25-tile grid; the
//! window, the theme and the frame clock are already the shipped ones.
//!
//! The app holds no credential of its own: a join attempt lives in
//! [`zoom_client_core::join::JoinPhase`], and the token inside it is a
//! `Secret` that cannot be printed. Nothing here writes to disk.

mod theme;

use iced::widget::{column, container, text};
use iced::{Alignment, Element, Length};

fn main() -> iced::Result {
    iced::application(App::new, update, view)
        .title("Zoom Rust")
        .theme(|_state: &App| theme::current().theme())
        .window_size((980.0, 640.0))
        .centered()
        .antialiasing(true)
        .run()
}

/// The whole application state. Deliberately tiny at M1's start: an expensive
/// idle state is the thing the RSS budget exists to catch.
#[derive(Debug, Default)]
struct App {}

impl App {
    fn new() -> Self {
        Self::default()
    }
}

/// Nothing is interactive yet. An empty enum is not a placeholder — it is the
/// statement that the window has no controls, and the compiler keeps `update`
/// exhaustive when M1 adds the first one.
#[derive(Debug, Clone)]
enum Message {}

fn update(_state: &mut App, message: Message) {
    match message {}
}

fn view(_state: &App) -> Element<'_, Message> {
    let t = theme::current();
    container(
        column![
            text("Zoom Rust").size(40),
            text("Một cuộc họp, một liên kết.").size(16),
        ]
        .spacing(theme::size::S3)
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .style(move |_theme| container::Style {
        background: Some(theme::color(t.bg).into()),
        text_color: Some(theme::color(t.text)),
        ..container::Style::default()
    })
    .into()
}
