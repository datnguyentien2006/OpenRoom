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
    /// The camera grid: decoded participant cameras once the media thread has
    /// produced any, and the synthetic grid before that (or when there is no
    /// session). Only the camera slots (`0..n`) are drawn here; the presenter's
    /// screen drives the Stage ([`stage_tile`](Self::stage_tile)) instead of a
    /// black grid cell. A camera with no picture yet is skipped rather than
    /// black-filled, so a room of seven shows seven tiles, not seven plus two
    /// blanks. The render governor still drops a tile it decides not to draw.
    pub fn tiles(&self) -> Vec<crate::tile::Tile> {
        let Some(live) = &self.live else {
            return self.grid.tiles();
        };
        // A session with no picture at all is still the synthetic grid: those
        // frames are the renderer's baseline before the first decode arrives.
        let nothing_yet = live
            .frames
            .lock()
            .map(|frames| !frames.iter().any(|cell| cell.is_some()))
            .unwrap_or(true);
        if nothing_yet {
            return self.grid.tiles();
        }
        self.camera_tiles()
    }

    /// The live camera tiles alone: the strip under a shared screen. There is no
    /// synthetic fallback here — under a Stage the strip shows the people
    /// actually sending, and a room with none shows no strip rather than 25
    /// placeholders.
    pub fn camera_tiles(&self) -> Vec<crate::tile::Tile> {
        let Some(live) = &self.live else {
            return Vec::new();
        };
        let Ok(frames) = live.frames.lock() else {
            return Vec::new();
        };
        camera_tiles_for(&frames, &live.layout, &self.grid)
    }

    /// The tile count the stage currently draws.
    pub fn tile_count(&self) -> usize {
        self.tiles().len()
    }

    /// Whether the room is sharing a screen this client subscribes to. The
    /// Stage takes the screen when it is; the camera grid is the whole screen
    /// when it is not.
    pub fn is_presenting(&self) -> bool {
        self.stage_slot().is_some()
    }

    /// The screen slot the room is presenting, if the presenter is one of the
    /// publishers this client subscribes to (a client cannot subscribe to its own
    /// screen). The screen half of the offer follows the camera half.
    pub fn stage_slot(&self) -> Option<usize> {
        let live = self.live.as_ref()?;
        let presenter = live.share.presenter.as_deref()?;
        live.layout.screen_slot_for(presenter)
    }

    /// The Stage: the presenter's screen, fitted with the room's chosen mode and
    /// the 1:1 pan. `None` when nobody is presenting, the presenter is this
    /// client, or the first screen frame has not arrived.
    pub fn stage_tile(&self) -> Option<crate::tile::Tile> {
        let live = self.live.as_ref()?;
        let slot = self.stage_slot()?;
        let frames = live.frames.lock().ok()?;
        let (generation, frame) = frames.get(slot)?.as_ref()?;
        Some(
            crate::tile::Tile::new(crate::media::live_id(slot), *generation, frame.clone())
                .with_fit(live.fit, live.pan),
        )
    }
}

/// The camera tiles from a live session's decoded frames, keeping only the
/// slots the grid's render governor draws.
///
/// A subscriber numbers one slot per m-line — a camera and a screen per
/// publisher — so a live room can have more camera slots than the grid's
/// [`TILES`](crate::grid::TILES)-cell render table. Every camera slot still
/// takes a render decision (a slot past the table clamps to the least important
/// cell); the presenter's screen alone is exempt, and it is drawn by
/// [`stage_tile`](Meeting::stage_tile), never here.
fn camera_tiles_for(
    frames: &[Option<(u64, std::sync::Arc<zoom_client_media::frame::YuvFrame>)>],
    layout: &crate::media::Layout,
    grid: &crate::grid::Grid,
) -> Vec<crate::tile::Tile> {
    // Before the layout arrives every slot is treated as a camera: that is the
    // pre-screen shape, and the layout lands long before the first picture.
    let cameras = if layout.publishers.is_empty() {
        frames.len()
    } else {
        layout.publishers.len().min(frames.len())
    };
    (0..cameras)
        .filter(|slot| grid.render_action(*slot).draw)
        .filter_map(|slot| {
            frames[slot].as_ref().map(|(generation, frame)| {
                crate::tile::Tile::new(crate::media::live_id(slot), *generation, frame.clone())
            })
        })
        .collect()
}

/// The live media thread and the buffer of newest decoded pictures per slot.
pub struct Live {
    pub handle: crate::media::Handle,
    pub frames: crate::media::Frames,
    /// The publishers, in the subscriber's offer order: cameras `0..n`, screens
    /// `n..2n`. Empty until the media thread's `Layout` event arrives.
    pub layout: crate::media::Layout,
    /// The room's presenter and share policy, from the seat's socket.
    pub share: crate::media::ShareState,
    /// How the Stage fits the presenter's screen into its cell. A shared screen
    /// opens in [`Fit::Contain`], not the grid's `Cover`: the whole picture is
    /// what a viewer is there to read, and a cropped one cuts the top line of
    /// the window in half.
    pub fit: crate::tile::Fit,
    /// The 1:1 pan offset, in source pixels; positive reveals the right/bottom.
    pub pan: [f32; 2],
}

/// A share opens whole, not cropped: the Stage's first fit is `Contain`, the
/// opposite of the grid tile's `Cover`. Naming it makes the intent testable and
/// keeps the default from drifting back to a crop.
pub const STAGE_FIT: crate::tile::Fit = crate::tile::Fit::Contain;

impl Live {
    /// A live session with no layout, presenter or fit yet: the media thread's
    /// events fill them in, and the camera grid is what the screen shows until
    /// they do.
    pub fn new(handle: crate::media::Handle, frames: crate::media::Frames) -> Self {
        Self {
            handle,
            frames,
            layout: crate::media::Layout::default(),
            share: crate::media::ShareState::default(),
            fit: STAGE_FIT,
            pan: [0.0, 0.0],
        }
    }

    /// Nudge the Stage's 1:1 pan by `(dx, dy)` source pixels. The clamp keeps the
    /// offset finite; the shader letterboxes anything past the picture, so it is
    /// a sanity bound rather than the visible edge.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.pan = pan_by(self.pan, dx, dy);
    }
}

/// The 1:1 pan after a nudge, in source pixels, clamped so the offset stays
/// finite however many presses land. Pure so the bound is testable without a
/// session or a GPU.
pub fn pan_by(pan: [f32; 2], dx: f32, dy: f32) -> [f32; 2] {
    /// Well past the widest screen a share can carry at 1:1, so it never clips a
    /// pan a person could want, and it keeps the arithmetic finite.
    const PAN_BOUND: f32 = 4096.0;
    [
        (pan[0] + dx).clamp(-PAN_BOUND, PAN_BOUND),
        (pan[1] + dy).clamp(-PAN_BOUND, PAN_BOUND),
    ]
}

/// The Stage bar's "who is sharing" name: the roster's display name for the
/// presenter id, or the id itself when the roster has no entry (a participant
/// who joined after this client) or an unusable one, or `None` when nobody is
/// presenting. Pure so the fallback is testable without a session.
///
/// A display name is remote input. A blank or whitespace-only one would leave the
/// bar reading " đang chia sẻ màn hình", so the id — which is always true — is
/// what that case shows.
pub fn presenter_label(presenter: Option<&str>, layout: &crate::media::Layout) -> Option<String> {
    let id = presenter?;
    let name = layout
        .name_for(id)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(id);
    Some(name.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stage_bar_names_the_presenter_from_the_roster() {
        // The bar used to print the participant id because the client kept only
        // the ids from the roster. The roster has the display name; the id is
        // the fallback, not the label.
        let mut layout = crate::media::Layout::default();
        layout
            .names
            .insert("d5c961b03f5f6063631beebe9854c16e".into(), "WebHost".into());
        assert_eq!(
            presenter_label(Some("d5c961b03f5f6063631beebe9854c16e"), &layout).as_deref(),
            Some("WebHost")
        );
        // A participant who joined after this client is not in the roster this
        // thread read at join: the id is still true, so it is what is shown.
        assert_eq!(
            presenter_label(Some("ffffffffffffffffffffffffffffffff"), &layout).as_deref(),
            Some("ffffffffffffffffffffffffffffffff")
        );
        // Nobody sharing: no name at all, and the bar falls back to its title.
        assert_eq!(presenter_label(None, &layout), None);
        // A display name is remote input: a blank or whitespace-only one would
        // leave the bar reading " đang chia sẻ màn hình", so the id is used.
        layout.names.insert("blank".into(), "   ".into());
        assert_eq!(
            presenter_label(Some("blank"), &layout).as_deref(),
            Some("blank")
        );
    }

    #[test]
    fn a_camera_slot_past_the_grid_table_is_still_governed() {
        use crate::grid::{Grid, TILE_H, TILE_W, TILES};
        let mut grid = Grid::new(30);
        grid.set_focus(Some(0));
        // Level 4 drops the non-focused cells. A camera slot numbered past the
        // grid's 25-cell table must take that same decision, not draw for free.
        grid.configure_render(16.7, 1.0, Some(4));
        let frame = std::sync::Arc::new(zoom_client_media::frame::YuvFrame::black(TILE_W, TILE_H));
        let frames: Vec<Option<(u64, std::sync::Arc<_>)>> = (0..TILES + 4)
            .map(|i| Some((i as u64 + 1, std::sync::Arc::clone(&frame))))
            .collect();
        let layout = crate::media::Layout {
            publishers: (0..TILES + 4).map(|i| format!("p{i}")).collect(),
            ..Default::default()
        };
        let tiles = camera_tiles_for(&frames, &layout, &grid);
        assert_eq!(
            tiles.len(),
            1,
            "a camera slot past the grid table was drawn"
        );
        assert_eq!(tiles[0].id(), crate::media::live_id(0));
    }

    #[test]
    fn a_pan_nudge_accumulates_in_source_pixels() {
        let p = pan_by([10.0, -4.0], 120.0, -8.0);
        assert_eq!(p, [130.0, -12.0]);
    }

    #[test]
    fn a_pan_nudge_is_clamped_so_the_offset_stays_finite() {
        // The bound is a sanity limit, not the visible edge: it keeps a stream of
        // presses from running the shader's arithmetic off the end of f32.
        let mut pan = [0.0, 0.0];
        for _ in 0..1000 {
            pan = pan_by(pan, 1_000.0, -1_000.0);
        }
        assert!(pan.iter().all(|v| v.is_finite()), "{pan:?}");
        assert_eq!(pan, [4096.0, -4096.0]);
    }
}
