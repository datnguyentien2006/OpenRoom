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
pub mod settings;
pub mod share;
pub mod welcome;

use iced::widget::qr_code;
use iced::widget::{MouseArea, button, container, row, text};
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

/// Which face of the in-meeting side drawer is showing. One panel at a time, so
/// the app carries an `Option<PanelTab>` rather than two independent flags that
/// could both be set. The tabs are the meeting's two collab surfaces: the
/// participants list and the chat transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelTab {
    /// The participants list (the room's roster).
    People,
    /// The chat transcript and its composer.
    Chat,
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
    pub stats: Option<Box<openroom_client_media::pipeline::Stats>>,
    /// The canceller the media thread selected for this meeting, parsed once from
    /// `OPENROOM_AEC` at join. The dock reads it so the echo warning reflects the real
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
    /// The camera gallery: this client's own self-view cell (when the build has
    /// a camera), then one card per publisher it subscribes to — the camera
    /// slots `0..publishers.len()` — whether or not that slot has a decoded
    /// picture. A slot with a picture is the shader tile; a slot without one is
    /// a placeholder card carrying the participant's name, so a room never
    /// collapses to a black slab when a presenter stops sharing. The presenter's
    /// screen drives the Stage ([`stage_tile`](Self::stage_tile)) and never
    /// appears here. The render governor still drops a *remote* cell it decides
    /// not to draw; the self-view is one canvas of this client's own picture and
    /// is not governed. The local client is not one of its own subscribers, so
    /// the remote count is the number of *peers*: a three-person room (two peers
    /// plus this client) draws the self-view and two peer cards, and that is the
    /// room's shape rather than a missing tile.
    pub fn tiles(&self) -> Vec<crate::tile::GalleryTile> {
        let Some(live) = &self.live else {
            return self.synthetic_tiles();
        };
        // The remote publishers this client subscribes to: empty until the
        // layout arrives, and empty when this client is alone. The self-view
        // below is separate because a client is never one of its own
        // subscribers.
        // The remote segment is cut to the current gallery page before the
        // self-view is prepended, so the local tile is always first and never
        // counts against the page. While a screen presents there is no page:
        // the Stage and its strip own the layout. The stored page is clamped
        // by the window function rather than written back here (tiles takes
        // &self); a shrunken room lands on its last page instead of past it.
        let window = if self.is_presenting() {
            None
        } else {
            Some(gallery_page_window(
                live.gallery_page,
                live.gallery_page_size,
                live.layout.publishers.len(),
            ))
        };
        let remote: Vec<crate::tile::GalleryTile> = if live.layout.publishers.is_empty() {
            Vec::new()
        } else {
            let guard = live.frames.lock();
            let frames: &[Option<(u64, std::sync::Arc<openroom_client_media::frame::YuvFrame>)>] =
                match &guard {
                    Ok(frames) => frames.as_slice(),
                    // A poisoned buffer costs the pictures, not the cards: every
                    // slot still draws its placeholder rather than collapsing to
                    // black.
                    Err(_) => &[],
                };
            gallery_tiles_for(frames, &live.layout, &self.grid, window)
        };
        // The local camera leads the grid, so a one-person room shows that
        // person rather than the synthetic baseline, and a larger room shows the
        // viewer beside the people they are watching.
        match self.self_cell() {
            Some(cell) => {
                let mut tiles = Vec::with_capacity(remote.len() + 1);
                tiles.push(cell);
                tiles.extend(remote);
                tiles
            }
            // A build with no camera keeps the pre-self-view shapes exactly: the
            // synthetic grid before a layout, the remote gallery after.
            None if remote.is_empty() => self.synthetic_tiles(),
            None => remote,
        }
    }

    /// The synthetic grid as gallery cells: the renderer's baseline before a
    /// subscriber layout arrives, or with no session at all. One source per
    /// cell, unnamed — there is no participant to label.
    fn synthetic_tiles(&self) -> Vec<crate::tile::GalleryTile> {
        self.grid
            .tiles()
            .into_iter()
            .map(|tile| {
                crate::tile::GalleryTile::Picture(crate::tile::NamedTile::new(tile, String::new()))
            })
            .collect()
    }

    /// Whether this meeting draws a self-view cell: a live session in a build
    /// with a camera. Without a camera (a headless build, or a subscribe-only
    /// meeting) there is nothing to show and the grid is unchanged.
    fn shows_self_view(&self) -> bool {
        self.live.is_some() && self.camera.is_some()
    }

    /// This client's own camera picture, for the self-view tile: the newest frame
    /// the video encode thread published, mirrored the way a mirror is. `None`
    /// while the camera is off, has been lost, or has not produced a frame yet.
    ///
    /// A client is never one of its own subscribers, so the room's decoded-frame
    /// buffer can never hold it; the encode thread's slot is the only source, and
    /// both the media loop and the encode thread empty it the moment the camera
    /// stops producing.
    fn self_tile(&self) -> Option<crate::tile::NamedTile> {
        let live = self.live.as_ref()?;
        let slot = live.camera_preview.lock().ok()?;
        let frame = slot.as_ref()?;
        Some(
            crate::tile::NamedTile::new(
                crate::tile::Tile::new(
                    LOCAL_CAMERA_ID,
                    frame.generation,
                    std::sync::Arc::clone(&frame.frame),
                )
                .with_mirror(true),
                self.name.clone(),
            )
            .with_participant_id(live.me.clone()),
        )
    }

    /// The self-view gallery cell: the picture when a frame has arrived, the
    /// participant's name card until it has (to match the gallery's own rule for
    /// a remote camera), or `None` when the meeting draws no self-view at all.
    fn self_cell(&self) -> Option<crate::tile::GalleryTile> {
        if !self.shows_self_view() {
            return None;
        }
        Some(match self.self_tile() {
            Some(tile) => crate::tile::GalleryTile::Picture(tile),
            None => crate::tile::GalleryTile::Placeholder(crate::tile::Placeholder {
                name: self.name.clone(),
                participant_id: self
                    .live
                    .as_ref()
                    .map_or_else(String::new, |live| live.me.clone()),
            }),
        })
    }

    /// Whether the synthetic grid is what this meeting paints this tick.
    ///
    /// The grid's frames are a placeholder. A meeting with no session draws
    /// them, and so does a session with no self-view whose subscriber layout has
    /// not arrived yet — see [`tiles`](Self::tiles). A self-view cell draws the
    /// person, and once a layout with publishers exists the decoded frames are
    /// drawn instead; in either case no synthetic frame reaches the screen, so
    /// [`Grid::tick`](crate::grid::Grid::tick) would regenerate 25 frames 60
    /// times a second for pictures nothing draws.
    pub fn shows_grid_frames(&self) -> bool {
        match &self.live {
            None => true,
            // A self-view cell draws the person, not the synthetic baseline: the
            // grid's frames would be generated for a picture nothing draws.
            Some(live) => live.layout.publishers.is_empty() && !self.shows_self_view(),
        }
    }

    /// The live camera tiles alone: the strip under a shared screen. There is no
    /// synthetic fallback here — under a Stage the strip shows the people
    /// actually sending, and a room with none shows no strip rather than 25
    /// placeholders. Each tile carries its participant's name, so the strip
    /// labels the people it draws.
    pub fn camera_tiles(&self) -> Vec<crate::tile::NamedTile> {
        let Some(live) = &self.live else {
            return Vec::new();
        };
        // Drop the frames guard before reading the self-view slot: the two are
        // different mutexes and nothing here should hold one while taking the
        // other.
        let mut tiles = {
            let Ok(frames) = live.frames.lock() else {
                return Vec::new();
            };
            camera_tiles_for(&frames, &live.layout, &self.grid)
        };
        // This client's own camera leads the strip, the way it leads the grid: a
        // client is not one of its own subscribers, so the strip would otherwise
        // never show the person running this build.
        if let Some(self_tile) = self.self_tile() {
            tiles.insert(0, self_tile);
        }
        tiles
    }

    /// The tile count the stage currently draws.
    pub fn tile_count(&self) -> usize {
        self.tiles().len()
    }

    /// Push the gallery's camera visibility to the media thread: the cameras
    /// on the current page are Visible, every other camera is Hidden, and a
    /// command goes out only for a slot whose priority actually changed.
    ///
    /// While a screen is presenting the strip takes the first MAX_THUMBS
    /// cameras instead, so the same rule covers it. Focused is never set
    /// here: the Stage's own ranking in the media loop owns the presenter's
    /// screen, and this sync only ever demotes or restores cameras. The
    /// shadow on Live records what was last sent, so re-syncing an unchanged
    /// room sends nothing.
    pub fn sync_gallery_priorities(&mut self) {
        use openroom_client_media::policy::Priority;
        let Some(live) = self.live.as_ref() else {
            return;
        };
        let total = live.layout.publishers.len();
        let presenting = self.is_presenting();
        let (page, size) = (live.gallery_page, live.gallery_page_size);
        let desired: Vec<Priority> = if presenting {
            (0..total)
                .map(|slot| {
                    if slot < meeting::MAX_THUMBS {
                        Priority::Visible
                    } else {
                        Priority::Hidden
                    }
                })
                .collect()
        } else {
            let (start, end) = gallery_page_window(page, size, total);
            (0..total)
                .map(|slot| {
                    if (start..end).contains(&slot) {
                        Priority::Visible
                    } else {
                        Priority::Hidden
                    }
                })
                .collect()
        };
        let Some(live) = self.live.as_mut() else {
            return;
        };
        for (slot, priority) in desired.iter().enumerate() {
            if live.gallery_priority_shadow.get(slot) != Some(priority) {
                live.handle.send(crate::media::Command::Priority {
                    slot,
                    priority: *priority,
                });
            }
        }
        live.gallery_priority_shadow = desired;
    }

    /// Whether a screen is on the Stage: a share this client subscribes to, or
    /// this client's own share (which it cannot subscribe to). The camera grid
    /// is the whole screen when neither is true.
    pub fn is_presenting(&self) -> bool {
        self.stage_slot().is_some() || self.local_stage().is_some()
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

    /// The Stage for a share this client is *running*, not watching.
    ///
    /// The room's presenter slot names who is presenting *to* this client, and a
    /// client is never one of its own subscribers, so [`stage_tile`](Self::stage_tile)
    /// cannot draw a local share. The capture thread publishes the frame it is
    /// encoding into [`Live::preview`], and that is the picture the Stage draws
    /// here: the same frame the encoder sends, with no decode round trip through
    /// the SFU. `None` while nothing is shared — the runtime clears the slot on
    /// every stop and loss, so a stale frame cannot outlive its share.
    pub fn local_stage(&self) -> Option<crate::tile::Tile> {
        let live = self.live.as_ref()?;
        let slot = live.preview.lock().ok()?;
        let frame = slot.as_ref()?;
        Some(
            crate::tile::Tile::new(
                LOCAL_STAGE_ID,
                frame.generation,
                std::sync::Arc::clone(&frame.frame),
            )
            .with_fit(live.fit, live.pan),
        )
    }

    /// Fill `out` with a cheap comparison key for every picture this meeting
    /// would draw now (see [`crate::app::VideoFrameSet`]).
    ///
    /// This is the hot path of the per-message redraw decision: it locks the
    /// frame buffer once, walks only the slots the current page can draw,
    /// reads the shared frame generation and both local preview generations,
    /// and never calls [`Self::tiles`] (which allocates owned names every
    /// call) or clones a display name (cards carry a hash). A still meeting
    /// produces the same key twice.
    pub(crate) fn video_frame_key(&self, out: &mut crate::app::VideoFrameSet) {
        out.clear();
        let Some(live) = &self.live else {
            // No live session: the synthetic grid is the picture (budget
            // probe path, not a live meeting's hot path).
            for tile in self.grid.tiles() {
                out.push_picture(tile.id(), tile.generation());
            }
            return;
        };
        out.frame_gen = live.frame_gen.load(std::sync::atomic::Ordering::Relaxed);
        let window = if self.is_presenting() {
            None
        } else {
            Some(gallery_page_window(
                live.gallery_page,
                live.gallery_page_size,
                live.layout.publishers.len(),
            ))
        };
        {
            let guard = live.frames.lock();
            let frames: &[Option<(u64, std::sync::Arc<openroom_client_media::frame::YuvFrame>)>] =
                match &guard {
                    Ok(frames) => frames.as_slice(),
                    Err(_) => &[],
                };
            // The Stage: the room presenter's screen slot and picture
            // generation (the same pair `screen_generation` reads).
            if let Some(slot) = self.stage_slot()
                && let Some((generation, _)) = frames.get(slot).and_then(|cell| cell.as_ref())
            {
                out.stage = Some((slot, *generation));
            }
            // The remote gallery cells, in the same page window, draw filter
            // and order as `gallery_tiles_for`: each visible slot is its
            // picture (texture id + generation) or its placeholder card.
            let slots = match window {
                Some((start, end)) => start..end.min(live.layout.publishers.len()),
                None => 0..live.layout.publishers.len(),
            };
            for slot in slots {
                if !self.grid.render_action(slot).draw {
                    continue;
                }
                match frames.get(slot).and_then(|cell| cell.as_ref()) {
                    Some((generation, _)) => {
                        out.push_picture(crate::media::live_id(slot), *generation);
                    }
                    None => {
                        let name = participant_label(&live.layout, slot);
                        out.push_card(slot, card_name_hash(&name));
                    }
                }
            }
        }
        // Preview slots are different mutexes from the frame buffer and are
        // taken one at a time after that guard is dropped (the tile path's
        // order). The self-view cell leads the grid when the build has a
        // camera: a picture when the preview slot holds one, a name card
        // until it does.
        let camera_preview = live
            .camera_preview
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|frame| frame.generation));
        let screen_preview = live
            .preview
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|frame| frame.generation));
        if self.shows_self_view() {
            let cell = match camera_preview {
                Some(generation) => crate::app::VideoCell::Picture(LOCAL_CAMERA_ID, generation),
                None => crate::app::VideoCell::Card {
                    slot: usize::MAX,
                    name_hash: card_name_hash(&self.name),
                },
            };
            out.cells.insert(0, cell);
        } else if out.cells.is_empty() {
            // `tiles()` falls back to the synthetic grid when a live session
            // has no self-view and nothing remote to draw yet; the key must
            // follow those changing synthetic pictures too.
            for tile in self.grid.tiles() {
                out.push_picture(tile.id(), tile.generation());
            }
        }
        out.camera_preview = camera_preview;
        out.screen_preview = screen_preview;
    }
}

/// FNV-1a of a card's display label: a stable 64-bit stand-in for the String
/// the presentation key used to clone, so a renamed participant still reads
/// as a change without allocating on the frame path.
fn card_name_hash(name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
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
    frames: &[Option<(u64, std::sync::Arc<openroom_client_media::frame::YuvFrame>)>],
    layout: &crate::media::Layout,
    grid: &crate::grid::Grid,
) -> Vec<crate::tile::NamedTile> {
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
                crate::tile::NamedTile::new(
                    crate::tile::Tile::new(crate::media::live_id(slot), *generation, frame.clone()),
                    participant_label(layout, slot),
                )
                .with_participant_id(participant_id_for(layout, slot))
            })
        })
        .collect()
}

/// The gallery cells for a live session: one per publisher the client
/// subscribes to (camera slots `0..publishers.len()`), each kept only when the
/// grid's render governor draws its slot. A slot with a decoded picture is the
/// shader [`Tile`](crate::tile::Tile); a slot without one is a
/// [`Placeholder`](crate::tile::Placeholder) card, so the gallery always has one
/// cell per participant instead of an empty black Stage after a share ends.
///
/// The presenter's screen is never a cell here: this only walks the camera
/// half, and a stale frame in a screen slot (`publishers.len() + i`) cannot
/// turn a card into a picture or keep the gallery empty.
fn gallery_tiles_for(
    frames: &[Option<(u64, std::sync::Arc<openroom_client_media::frame::YuvFrame>)>],
    layout: &crate::media::Layout,
    grid: &crate::grid::Grid,
    window: Option<(usize, usize)>,
) -> Vec<crate::tile::GalleryTile> {
    // The page window cuts by camera slot, not by position in the returned
    // vec: the governor filter below can drop a slot, and slicing after it
    // would shift every later slot onto the wrong page.
    let slots = match window {
        Some((start, end)) => start..end.min(layout.publishers.len()),
        None => 0..layout.publishers.len(),
    };
    slots
        .filter(|slot| grid.render_action(*slot).draw)
        .map(
            |slot| match frames.get(slot).and_then(|cell| cell.as_ref()) {
                Some((generation, frame)) => crate::tile::GalleryTile::Picture(
                    crate::tile::NamedTile::new(
                        crate::tile::Tile::new(
                            crate::media::live_id(slot),
                            *generation,
                            frame.clone(),
                        ),
                        participant_label(layout, slot),
                    )
                    .with_participant_id(participant_id_for(layout, slot)),
                ),
                None => crate::tile::GalleryTile::Placeholder(crate::tile::Placeholder {
                    name: participant_label(layout, slot),
                    participant_id: participant_id_for(layout, slot),
                }),
            },
        )
        .collect()
}

/// The participant id at `slot` in the subscriber's offer order (see
/// [`participant_label`]): the identity a reaction broadcast names, carried
/// on every tile so overlays anchor by id, not by display name.
fn participant_id_for(layout: &crate::media::Layout, slot: usize) -> String {
    layout.publishers.get(slot).cloned().unwrap_or_default()
}

/// The name the gallery draws on a publisher's card: the roster's display name
/// for the participant at `slot`, or the participant id when the roster has no
/// entry (a participant who joined after this client) or an unusable one. The id
/// is always true, so it is the fallback; a name is never invented.
fn participant_label(layout: &crate::media::Layout, slot: usize) -> String {
    let id = layout.publishers.get(slot).map_or("", String::as_str);
    layout
        .name_for(id)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(id)
        .to_string()
}

/// The live media thread and the buffer of newest decoded pictures per slot.
pub struct Live {
    pub handle: crate::media::Handle,
    pub frames: crate::media::Frames,
    /// The local share's preview slot, shared with the capture thread: the frame
    /// this client is encoding, for the Stage when this client presents.
    pub preview: crate::screen::PreviewSlot,
    /// The local camera's self-view slot, shared with the video encode thread:
    /// the frame this client is sending, for its own tile. `None` until the
    /// first frame is published, and again once the camera stops producing.
    pub camera_preview: crate::video::CameraPreviewSlot,
    /// The dock microphone meter's slot, shared with the capture tap the media
    /// thread builds: `LevelTap::read` writes the block's level and the send
    /// loop's mute gate zeroes it. The UI reads it lock-free, once per tick, to
    /// draw the meter — it is a display, not a signal, so it takes no message.
    pub mic: crate::media::MicLevel,
    /// This client's own participant id (from the media handle's start;
    /// refreshed on a Tier-2 `Reseated`). The self-view tile carries it so
    /// this participant's reactions anchor on their own tile.
    pub me: String,
    /// The publishers, in the subscriber's offer order: cameras `0..n`, screens
    /// `n..2n`. Empty until the media thread's `Layout` event arrives.
    pub layout: crate::media::Layout,
    /// The room's presenter and share policy, from the seat's socket.
    pub share: crate::media::ShareState,
    /// The shared monotonic picture-generation counter: bumped by the media
    /// thread on every decoded picture, buffer clear/purge and local preview
    /// change. The UI's presentation key reads it
    /// ([`Meeting::video_frame_key`]).
    pub frame_gen: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// How the Stage fits the presenter's screen into its cell. A shared screen
    /// opens in [`Fit::Contain`], not the grid's `Cover`: the whole picture is
    /// what a viewer is there to read, and a cropped one cuts the top line of
    /// the window in half.
    pub fit: crate::tile::Fit,
    /// The 1:1 pan offset, in source pixels; positive reveals the right/bottom.
    pub pan: [f32; 2],
    /// The gallery page the remote cameras are cut into. Zero-based; clamped
    /// into range wherever it is read (see gallery_page_window), so a room
    /// that shrinks under a later page cannot blank the grid.
    pub gallery_page: usize,
    /// How many remote cameras one gallery page draws, resolved once from
    /// OPENROOM_GALLERY_PAGE_SIZE (see gallery_page_size) when the session is built.
    pub gallery_page_size: usize,
    /// The last priority sent per camera slot by Meeting::sync_gallery_priorities,
    /// indexed by camera slot and empty until the first sync. The diff against
    /// this is what keeps a sync that changes nothing from sending anything.
    pub gallery_priority_shadow: Vec<openroom_client_media::policy::Priority>,
    /// The monotonic clock reading when this session was built, so the dock can
    /// show the time in this meeting. It restarts only when the session itself
    /// is rebuilt (a Tier-2 reseat), which is when the call really restarts.
    pub joined_ms: u64,
}

/// A share opens whole, not cropped: the Stage's first fit is `Contain`, the
/// opposite of the grid tile's `Cover`. Naming it makes the intent testable and
/// keeps the default from drifting back to a crop.
pub const STAGE_FIT: crate::tile::Fit = crate::tile::Fit::Contain;

/// The texture id a local share's Stage tile uses. It must not collide with a
/// decoded slot's [`crate::media::live_id`] (which counts from `1 << 40`), so a
/// local preview and a remote picture can never share one GPU texture.
pub const LOCAL_STAGE_ID: u64 = 1 << 45;

/// The texture id the local self-view tile uses. Distinct from a decoded slot's
/// [`crate::media::live_id`] (which counts from `1 << 40`) and from the local
/// share's [`LOCAL_STAGE_ID`] (`1 << 45`), so a self-view, a remote picture and
/// a local share can never share one GPU texture.
pub const LOCAL_CAMERA_ID: u64 = 1 << 44;

impl Live {
    /// A live session with no layout, presenter or fit yet: the media thread's
    /// events fill them in, and the camera grid is what the screen shows until
    /// they do.
    pub fn new(handle: crate::media::Handle, frames: crate::media::Frames) -> Self {
        // Read the slots before the handle moves into the struct.
        let preview = handle.preview();
        let camera_preview = handle.camera_preview();
        let frame_gen = handle.frame_gen();
        let mic = handle.mic_level();
        let me = handle.me().to_string();
        Self {
            handle,
            frames,
            preview,
            camera_preview,
            frame_gen,
            mic,
            me,
            layout: crate::media::Layout::default(),
            share: crate::media::ShareState::default(),
            fit: STAGE_FIT,
            pan: [0.0, 0.0],
            gallery_page: 0,
            gallery_page_size: gallery_page_size_from_env(),
            gallery_priority_shadow: Vec::new(),
            joined_ms: crate::app::reaction_now_ms(),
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

/// How many remote cameras one gallery page draws. Nine is a 3x3 wall: large
/// enough that page turns are rare in an ordinary room, small enough that the
/// cards past the first page are the ones a squeeze would demote anyway.
pub const DEFAULT_GALLERY_PAGE_SIZE: usize = 9;

/// The gallery page size from an env value: trimmed and parsed as a count,
/// clamped to 4..=25, with an absent, blank or unparsable value falling back
/// to DEFAULT_GALLERY_PAGE_SIZE. Pure over the string so the matrix is
/// testable without a session (the same shape as gpu::msaa).
pub fn gallery_page_size(value: Option<&str>) -> usize {
    value
        .and_then(|value| value.trim().parse::<usize>().ok())
        .map(|size| size.clamp(4, 25))
        .unwrap_or(DEFAULT_GALLERY_PAGE_SIZE)
}

/// The gallery page size for this process, read once from OPENROOM_GALLERY_PAGE_SIZE
/// at Live construction and stored on the session, so a page turn can never
/// re-read the environment mid-meeting.
fn gallery_page_size_from_env() -> usize {
    gallery_page_size(std::env::var("OPENROOM_GALLERY_PAGE_SIZE").ok().as_deref())
}

/// How many pages total cameras take at size a page. Always at least one,
/// so an empty room still has a page 0 to sit on and the pager can compare
/// against it instead of special-casing zero.
pub fn gallery_total_pages(total: usize, size: usize) -> usize {
    total.div_ceil(size.max(1)).max(1)
}

/// The stored page clamped into the pages total actually has, so a page
/// chosen for a larger room lands on the last page of a room that shrank
/// under it rather than past its end.
pub fn gallery_clamped_page(page: usize, size: usize, total: usize) -> usize {
    page.min(gallery_total_pages(total, size) - 1)
}

/// The half-open camera-slot range [start, end) the page draws: the page
/// clamped to the last page that exists, then cut from total. An empty room
/// draws nothing. Pure, so the shrink arithmetic is pinned by a test rather
/// than by a meeting that loses people mid-call.
pub fn gallery_page_window(page: usize, size: usize, total: usize) -> (usize, usize) {
    if total == 0 {
        return (0, 0);
    }
    let size = size.max(1);
    let start = (gallery_clamped_page(page, size, total) * size).min(total);
    let end = (start + size).min(total);
    (start, end)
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
/// to), and offers the two settings toggles. The 54 px chrome, the brand, the
/// room-meta pill and the centre-fading red hairline are the prototype's
/// `.topbar`.
fn chrome<'a>(tokens: Tokens, app: &App) -> Element<'a, Message> {
    let lang = app.lang;
    // The mark and the wordmark: the 3D squircle logo is the embedded
    // `#icon-room` vector, not a text stand-in.
    let brand = row![
        crate::ui::icons::svg_icon(crate::ui::icons::Icon::RoomLogo, 30.0),
        text(crate::i18n::t(lang, crate::i18n::K::AppTitle))
            .size(15)
            .font(iced::Font {
                weight: iced::font::Weight::ExtraBold,
                ..iced::Font::with_name("Inter")
            }),
    ]
    .spacing(size::S2)
    .align_y(Alignment::Center);

    // The room-meta pill: the red live dot, the room this client is in (the
    // deployment it is pointed at before a room exists), and the measured
    // latency while a call is live. The prototype's `.room-meta`.
    let room = if app.screen == Screen::Meeting && !app.prejoin.room.is_empty() {
        app.prejoin.room.clone()
    } else {
        app.server.clone()
    };
    let latency = if app.screen == Screen::Meeting {
        app.net_rtt_ms
            .map(|ms| format!(" · {ms:.0} ms"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let meta = container(
        row![
            container(
                iced::widget::Space::new()
                    .width(Length::Fixed(7.0))
                    .height(Length::Fixed(7.0)),
            )
            .style(move |_| style::pulse_dot(tokens)),
            text(format!("{room}{latency}")).size(12),
        ]
        .spacing(size::S2)
        .align_y(Alignment::Center),
    )
    .padding([size::S1, size::S3])
    .style(move |_| style::room_meta(tokens));

    // The two switches are icon-only, their words in the floating tooltip (the
    // prototype's `data-tip`). The language control keeps its short tag as its
    // face: there is no globe glyph, and "EN"/"VI" is what it means.
    let language = tip(
        button(text(app.lang.toggle().tag()).size(11))
            .padding([size::S1, size::S2])
            .on_press(Message::ToggleLanguage)
            .style(move |_, status| style::quiet(tokens, status)),
        crate::i18n::t(lang, crate::i18n::K::CommonLanguage),
    );
    let theme = tip(
        button(tinted_icon(
            if app.dark {
                crate::ui::icons::Icon::Sun
            } else {
                crate::ui::icons::Icon::Moon
            },
            color(tokens.text),
            15.0,
        ))
        .padding([size::S1, size::S2])
        .on_press(Message::ToggleTheme)
        .style(move |_, status| style::quiet(tokens, status)),
        crate::i18n::t(lang, crate::i18n::K::CommonTheme),
    );

    let bar = row![
        brand,
        meta,
        iced::widget::Space::new().width(Length::Fill),
        language,
        theme
    ]
    .spacing(size::S3)
    .align_y(Alignment::Center)
    .padding([size::S3, size::S4])
    .width(Length::Fill);

    let bar = container(bar)
        .width(Length::Fill)
        .style(move |_| style::bar(tokens));
    // The redesign's hairline under the chrome, fading out at both ends (the
    // prototype's gradient rule at 60% opacity), now in the selection indigo
    // rather than red. A canvas because a container can paint one flat colour
    // only.
    let hairline = iced::widget::canvas::Canvas::new(TopHairline {
        ink: color(tokens.indigo),
    })
    .width(Length::Fill)
    .height(Length::Fixed(size::BORDER_HAIRLINE));

    iced::widget::column![bar, hairline].into()
}

/// The 1 px rule under the top bar: transparent at both ends, the Deep Red in
/// the middle, exactly as the prototype's `.topbar::after`.
struct TopHairline {
    ink: iced::Color,
}

impl<Message> iced::widget::canvas::Program<Message> for TopHairline {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<iced::widget::canvas::Geometry> {
        let mut frame = iced::widget::canvas::Frame::new(renderer, bounds.size());
        let width = bounds.width.max(1.0);
        let line = iced::widget::canvas::Path::rectangle(
            iced::Point::new(0.0, 0.0),
            iced::Size::new(width, bounds.height.max(1.0)),
        );
        let ink = iced::Color { a: 0.6, ..self.ink };
        let clear = iced::Color { a: 0.0, ..ink };
        let gradient = iced::widget::canvas::gradient::Linear::new(
            iced::Point::new(0.0, 0.0),
            iced::Point::new(width, 0.0),
        )
        .add_stop(0.0, clear)
        .add_stop(0.5, ink)
        .add_stop(1.0, clear);
        frame.fill(&line, gradient);
        vec![frame.into_geometry()]
    }
}

/// A floating tooltip over `content`: the inverted pill [`style::tooltip`]
/// draws, so a one-word label stays legible over the chrome.
fn tip<'a>(content: impl Into<Element<'a, Message>>, label: &str) -> Element<'a, Message> {
    iced::widget::tooltip(
        content,
        text(label.to_string()).size(11),
        iced::widget::tooltip::Position::Bottom,
    )
    .gap(6.0)
    .style(style::tooltip)
    .into()
}

/// One glyph tinted with the ink a control's state resolves.
fn tinted_icon(
    icon: crate::ui::icons::Icon,
    ink: iced::Color,
    size: f32,
) -> iced::widget::svg::Svg<'static> {
    crate::ui::icons::svg_icon(icon, size)
        .style(move |_, _| iced::widget::svg::Style { color: Some(ink) })
}

/// The error notice: a heading and the server's own sentence underneath,
/// because the server is the authority on why it said no. The heading is
/// already localised by whoever built the [`Notice`] — a sentence with numbers
/// in it (`err.roomIdLen`) cannot be a bare key, so the construction site fills
/// it and this function only draws the string.
///
/// Drawn as a floating card (the Close `x` is the existing
/// [`DismissError`](crate::app::Message::DismissError)) and placed by
/// [`notice_layer`] when a screen wants it over the page instead of in a row.
/// It dismisses itself after six seconds (the web toast's rule), paused while
/// the pointer is over it; the Close dismisses it at once.
pub fn notice<'a>(
    tokens: Tokens,
    lang: crate::i18n::Lang,
    notice: &Notice,
) -> Element<'a, Message> {
    let mut body = iced::widget::column![
        iced::widget::row![
            text(notice.heading.clone()).size(15),
            iced::widget::Space::new().width(Length::Fill),
            container(
                button(text("\u{00D7}").size(15))
                    .padding([0.0, size::S1])
                    .on_press(Message::DismissError)
                    .style(move |_, status| style::quiet(tokens, status)),
            )
            .id(notice_close_id()),
        ]
        .align_y(Alignment::Center),
    ]
    .spacing(size::S1);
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
        .max_width(560.0)
        .style(move |_| style::toast(tokens))
        .into()
}

/// The notice as a Stack layer: the floating card at the window's top right,
/// over the page. A screen pushes it after its content and before its modals,
/// so an error never takes a row from the layout under it.
pub fn notice_layer<'a>(
    tokens: Tokens,
    lang: crate::i18n::Lang,
    card: &Notice,
) -> Element<'a, Message> {
    // `card`, not `notice`: the parameter would shadow the function below.
    container(
        MouseArea::new(notice(tokens, lang, card))
            .on_enter(Message::NoticeHover(true))
            .on_exit(Message::NoticeHover(false)),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(size::S4)
    .align_x(iced::alignment::Horizontal::Right)
    .align_y(iced::alignment::Vertical::Top)
    .into()
}

/// The `widget::Id` of the notice's Close control, so a UI test presses the `x`
/// rather than guessing its corner.
pub fn notice_close_id() -> iced::widget::Id {
    iced::widget::Id::from("notice-close")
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
        let frame = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(
            TILE_W, TILE_H,
        ));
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
        assert_eq!(tiles[0].tile.id(), crate::media::live_id(0));
    }

    /// A live meeting with a camera supervisor in `state`, no publishers and no
    /// share: the shape a one-person room has the instant they join.
    fn self_view_meeting(state: openroom_client_media::camera_supervisor::CameraState) -> Meeting {
        let handle = crate::media::Handle::start(
            crate::media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: openroom_client_core::secret::Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        let live = Live::new(handle, frames);
        Meeting {
            grid: crate::grid::Grid::new(30),
            fps: 30,
            name: "Me".into(),
            live: Some(live),
            mic: None,
            camera: Some(crate::media::CameraReply {
                state,
                counters: openroom_client_media::camera_supervisor::Counters::default(),
                last_error: None,
            }),
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        }
    }

    #[test]
    fn a_running_camera_leads_the_grid_with_the_mirrored_self_view() {
        use openroom_client_media::camera_supervisor::CameraState;
        let meeting = self_view_meeting(CameraState::Running);
        // The self-view replaces the synthetic baseline in a one-person room: 25
        // generated frames nothing draws is exactly the waste to avoid.
        assert!(
            !meeting.shows_grid_frames(),
            "the synthetic baseline was generated behind a self-view"
        );
        // Before the first frame the cell is the participant's name card...
        match &meeting.tiles()[0] {
            crate::tile::GalleryTile::Placeholder(card) => assert_eq!(card.name, "Me"),
            crate::tile::GalleryTile::Picture(_) => panic!("no frame yet drew a picture"),
        }
        // ...and once a frame arrives it becomes the mirrored picture.
        let frame = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
        if let Some(live) = meeting.live.as_ref()
            && let Ok(mut slot) = live.camera_preview.lock()
        {
            *slot = Some(crate::screen::PreviewFrame {
                generation: 5,
                frame,
            });
        }
        let tiles = meeting.tiles();
        assert_eq!(tiles.len(), 1, "a one-person room draws the one person");
        match &tiles[0] {
            crate::tile::GalleryTile::Picture(named) => {
                assert_eq!(
                    named.tile.id(),
                    LOCAL_CAMERA_ID,
                    "the self-view did not use its own texture id"
                );
                assert_eq!(named.name, "Me");
                assert!(named.tile.is_mirrored(), "the self-view is not mirrored");
            }
            crate::tile::GalleryTile::Placeholder(_) => panic!("a frame did not become a picture"),
        }
    }

    #[test]
    fn turning_the_camera_off_clears_the_self_view() {
        use openroom_client_media::camera_supervisor::CameraState;
        let meeting = self_view_meeting(CameraState::Running);
        let live = meeting.live.as_ref().expect("a live meeting");
        let frame = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
        if let Ok(mut slot) = live.camera_preview.lock() {
            *slot = Some(crate::screen::PreviewFrame {
                generation: 1,
                frame,
            });
        }
        assert!(matches!(
            meeting.tiles()[0],
            crate::tile::GalleryTile::Picture(_)
        ));
        // What the media loop does on Off / Lost / Retrying / a leave: empty the
        // slot. A stale frozen face must not stay stuck on the grid.
        if let Ok(mut slot) = live.camera_preview.lock() {
            *slot = None;
        }
        match &meeting.tiles()[0] {
            crate::tile::GalleryTile::Placeholder(card) => assert_eq!(card.name, "Me"),
            crate::tile::GalleryTile::Picture(_) => {
                panic!("a cleared camera still shows a picture")
            }
        }
    }

    #[test]
    fn a_meeting_without_a_camera_keeps_the_synthetic_baseline() {
        // The negative control: a build with no camera (or a subscribe-only
        // meeting) must not change the grid the budget milestone measures.
        let handle = crate::media::Handle::start(
            crate::media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: openroom_client_core::secret::Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        let live = Live::new(handle, frames);
        let meeting = Meeting {
            grid: crate::grid::Grid::new(30),
            fps: 30,
            name: "Me".into(),
            live: Some(live),
            mic: None,
            camera: None,
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        };
        assert!(meeting.shows_grid_frames());
        assert_eq!(meeting.tiles().len(), crate::grid::TILES);
    }

    #[test]
    fn the_self_view_leads_the_camera_strip_under_a_share() {
        use openroom_client_media::camera_supervisor::CameraState;
        let mut meeting = self_view_meeting(CameraState::Running);
        let live = meeting.live.as_mut().expect("a live meeting");
        live.layout.publishers.push("p1".to_string());
        live.layout
            .names
            .insert("p1".to_string(), "WebHost".to_string());
        let remote = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
        if let Ok(mut cells) = live.frames.lock() {
            cells.clear();
            cells.resize(1, None);
            cells[0] = Some((1, remote));
        }
        let self_frame =
            std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
        if let Ok(mut slot) = live.camera_preview.lock() {
            *slot = Some(crate::screen::PreviewFrame {
                generation: 1,
                frame: self_frame,
            });
        }
        let strip = meeting.camera_tiles();
        assert_eq!(strip.len(), 2, "self plus one remote");
        assert_eq!(strip[0].tile.id(), LOCAL_CAMERA_ID);
        assert_eq!(strip[0].name, "Me");
        assert_eq!(strip[1].name, "WebHost");
    }

    #[test]
    fn a_stopped_share_leaves_a_card_for_every_publisher() {
        // The defect: a stale decoded screen frame sat in a SCREEN slot
        // (`publishers.len() + i`), the old `nothing_yet` check saw it and
        // returned `camera_tiles()` — empty with no camera pictures — so the
        // grid laid out zero tiles over the black stage. With no presenter the
        // gallery must draw one card per publisher from the layout, names and
        // all, and never treat a screen frame as a camera.
        let handle = crate::media::Handle::start(
            crate::media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: openroom_client_core::secret::Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        let mut live = Live::new(handle, frames);
        live.layout.publishers.push("p1".to_string());
        live.layout.publishers.push("p2".to_string());
        live.layout.names.insert("p1".to_string(), "An".to_string());
        live.layout
            .names
            .insert("p2".to_string(), "Binh".to_string());
        live.share.presenter = None;
        // Two camera slots and two screen slots; only a screen slot decoded. The
        // stale screen frame is what used to make `nothing_yet` false.
        let stale = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
        if let Ok(mut cells) = live.frames.lock() {
            cells.clear();
            cells.resize(4, None);
            cells[2] = Some((1, std::sync::Arc::clone(&stale)));
        }
        let meeting = Meeting {
            grid: crate::grid::Grid::new(30),
            fps: 30,
            name: "Me".into(),
            live: Some(live),
            mic: None,
            camera: None,
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        };

        let tiles = meeting.tiles();
        assert_eq!(tiles.len(), 2, "one card per publisher, not a black slab");
        let names: Vec<String> = tiles
            .iter()
            .map(|tile| match tile {
                crate::tile::GalleryTile::Placeholder(card) => card.name.clone(),
                crate::tile::GalleryTile::Picture(_) => {
                    panic!("a camera slot with no picture was drawn as a picture")
                }
            })
            .collect();
        assert_eq!(names, vec!["An".to_string(), "Binh".to_string()]);
    }

    #[test]
    fn a_picture_tile_carries_its_participants_name() {
        // The gallery and the camera strip label a decoded picture with its
        // participant, so a solid-black frame still says who it is. Before the
        // name was carried on the tile, only a placeholder had one.
        let handle = crate::media::Handle::start(
            crate::media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: openroom_client_core::secret::Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        let mut live = Live::new(handle, frames);
        live.layout.publishers.push("p1".to_string());
        live.layout
            .names
            .insert("p1".to_string(), "WebHost".to_string());
        let picture = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
        if let Ok(mut cells) = live.frames.lock() {
            cells.clear();
            cells.resize(1, None);
            cells[0] = Some((1, picture));
        }
        let meeting = Meeting {
            grid: crate::grid::Grid::new(30),
            fps: 30,
            name: "Me".into(),
            live: Some(live),
            mic: None,
            camera: None,
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        };

        match &meeting.tiles()[0] {
            crate::tile::GalleryTile::Picture(named) => assert_eq!(
                named.name, "WebHost",
                "a decoded gallery tile lost its participant name"
            ),
            crate::tile::GalleryTile::Placeholder(_) => {
                panic!("a decoded slot was drawn as a placeholder")
            }
        }
        assert_eq!(
            meeting.camera_tiles()[0].name,
            "WebHost",
            "a camera-strip tile lost its participant name"
        );
    }

    #[test]
    fn a_local_share_draws_its_own_preview_on_the_stage() {
        // A client cannot subscribe to its own publisher, so the room's
        // presenter slot never names a local sharer and `stage_tile` is None.
        // The capture thread's preview slot is what puts the local share on the
        // Stage; while it is empty there is nothing to present, and once the
        // slot is cleared the Stage must go back to the grid.
        let handle = crate::media::Handle::start(
            crate::media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: openroom_client_core::secret::Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        let live = Live::new(handle, frames);
        let meeting = Meeting {
            grid: crate::grid::Grid::new(30),
            fps: 30,
            name: "Me".into(),
            live: Some(live),
            mic: None,
            camera: None,
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        };
        assert!(
            meeting.local_stage().is_none(),
            "an idle meeting drew a local preview"
        );
        assert!(!meeting.is_presenting());

        let frame = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
        let preview = &meeting.live.as_ref().unwrap().preview;
        *preview.lock().unwrap() = Some(crate::screen::PreviewFrame {
            generation: 3,
            frame,
        });
        let tile = meeting.local_stage().expect("a shared frame must draw");
        assert_eq!(tile.id(), LOCAL_STAGE_ID);
        assert!(meeting.is_presenting(), "a local share must take the Stage");

        *preview.lock().unwrap() = None;
        assert!(
            meeting.local_stage().is_none(),
            "a cleared preview must not draw"
        );
        assert!(!meeting.is_presenting());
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

    #[test]
    fn gallery_page_size_parses_and_clamps() {
        // Absent, blank and unparsable values are the default page; a number
        // is clamped into 4..=25 so a tiny or huge env value cannot make a
        // page of one card or a wall of fifty.
        assert_eq!(gallery_page_size(None), 9);
        assert_eq!(gallery_page_size(Some("")), 9);
        assert_eq!(gallery_page_size(Some("abc")), 9);
        assert_eq!(gallery_page_size(Some("4")), 4);
        assert_eq!(gallery_page_size(Some("25")), 25);
        assert_eq!(gallery_page_size(Some("26")), 25);
        assert_eq!(gallery_page_size(Some("2")), 4);
        assert_eq!(gallery_page_size(Some(" 12 ")), 12);
        assert_eq!(gallery_page_size(Some("0")), 4);
    }

    #[test]
    fn gallery_pages_and_windows_clamp_to_the_last_page() {
        // Page counts at size 9: an empty room still has one page to sit on.
        assert_eq!(gallery_total_pages(0, 9), 1);
        assert_eq!(gallery_total_pages(1, 9), 1);
        assert_eq!(gallery_total_pages(2, 9), 1);
        assert_eq!(gallery_total_pages(9, 9), 1);
        assert_eq!(gallery_total_pages(10, 9), 2);
        assert_eq!(gallery_total_pages(25, 9), 3);
        assert_eq!(gallery_total_pages(100, 9), 12);
        // Windows: interior pages cut by size, the last page by what is left,
        // and a page past the end clamps onto the last page that exists.
        assert_eq!(gallery_page_window(0, 9, 0), (0, 0));
        assert_eq!(gallery_page_window(3, 9, 0), (0, 0));
        assert_eq!(gallery_page_window(0, 9, 1), (0, 1));
        assert_eq!(gallery_page_window(7, 9, 1), (0, 1));
        assert_eq!(gallery_page_window(0, 9, 2), (0, 2));
        assert_eq!(gallery_page_window(0, 9, 9), (0, 9));
        assert_eq!(gallery_page_window(1, 9, 9), (0, 9));
        assert_eq!(gallery_page_window(0, 9, 10), (0, 9));
        assert_eq!(gallery_page_window(1, 9, 10), (9, 10));
        assert_eq!(gallery_page_window(2, 9, 10), (9, 10));
        assert_eq!(gallery_page_window(0, 9, 25), (0, 9));
        assert_eq!(gallery_page_window(1, 9, 25), (9, 18));
        assert_eq!(gallery_page_window(2, 9, 25), (18, 25));
        assert_eq!(gallery_page_window(9, 9, 25), (18, 25));
        assert_eq!(gallery_page_window(0, 9, 100), (0, 9));
        assert_eq!(gallery_page_window(11, 9, 100), (99, 100));
        assert_eq!(gallery_page_window(12, 9, 100), (99, 100));
        // A room that shrinks under a later page: the stored page clamps to
        // the last page of what is left instead of drawing an empty page.
        assert_eq!(gallery_clamped_page(2, 9, 3), 0);
        assert_eq!(gallery_page_window(2, 9, 3), (0, 3));
        assert_eq!(gallery_clamped_page(2, 9, 10), 1);
        assert_eq!(gallery_page_window(2, 9, 10), (9, 10));
    }

    /// A live meeting with `count` named publishers (p0.. with roster names
    /// P0..), page size pinned to 9 so the env cannot move the matrix, and an
    /// optional running camera for the self-view.
    fn gallery_meeting(count: usize, camera: bool) -> Meeting {
        let handle = crate::media::Handle::start(
            crate::media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: openroom_client_core::secret::Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        let mut live = Live::new(handle, frames);
        live.gallery_page_size = 9;
        live.layout.publishers = (0..count).map(|i| format!("p{i}")).collect();
        for i in 0..count {
            live.layout.names.insert(format!("p{i}"), format!("P{i}"));
        }
        Meeting {
            grid: crate::grid::Grid::new(30),
            fps: 30,
            name: "Me".into(),
            live: Some(live),
            mic: None,
            camera: camera.then_some(crate::media::CameraReply {
                state: openroom_client_media::camera_supervisor::CameraState::Running,
                counters: openroom_client_media::camera_supervisor::Counters::default(),
                last_error: None,
            }),
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        }
    }

    fn gallery_tile_names(meeting: &Meeting) -> Vec<String> {
        meeting
            .tiles()
            .iter()
            .map(|tile| match tile {
                crate::tile::GalleryTile::Placeholder(card) => card.name.clone(),
                crate::tile::GalleryTile::Picture(named) => named.name.clone(),
            })
            .collect()
    }

    #[test]
    fn the_gallery_pages_the_remote_segment_and_keeps_self_first() {
        // 25 publishers at 9 a page plus the self-view: each page is the
        // self-view and its nine remotes, in roster order.
        let mut meeting = gallery_meeting(25, true);
        let page0: Vec<String> = std::iter::once("Me".to_string())
            .chain((0..9).map(|i| format!("P{i}")))
            .collect();
        assert_eq!(gallery_tile_names(&meeting), page0);
        meeting.live.as_mut().expect("live").gallery_page = 1;
        let page1: Vec<String> = std::iter::once("Me".to_string())
            .chain((9..18).map(|i| format!("P{i}")))
            .collect();
        assert_eq!(gallery_tile_names(&meeting), page1);
        meeting.live.as_mut().expect("live").gallery_page = 2;
        let page2: Vec<String> = std::iter::once("Me".to_string())
            .chain((18..25).map(|i| format!("P{i}")))
            .collect();
        assert_eq!(gallery_tile_names(&meeting), page2);
    }

    #[test]
    fn a_room_within_one_page_draws_exactly_as_before() {
        // At or under the page size the window is the whole roster, so the
        // gallery is the self-view plus every publisher in order - no
        // slicing effect at all.
        let meeting = gallery_meeting(9, true);
        let all: Vec<String> = std::iter::once("Me".to_string())
            .chain((0..9).map(|i| format!("P{i}")))
            .collect();
        assert_eq!(gallery_tile_names(&meeting), all);
        let small = gallery_meeting(2, false);
        assert_eq!(gallery_tile_names(&small), vec!["P0", "P1"]);
    }

    #[test]
    fn a_shrunken_room_clamps_the_stored_page_in_tiles() {
        // Page 2 of 25, then the room shrinks to 3: the tiles clamp onto the
        // only page that remains rather than drawing an empty page.
        let mut meeting = gallery_meeting(25, true);
        meeting.live.as_mut().expect("live").gallery_page = 2;
        let live = meeting.live.as_mut().expect("live");
        live.layout.publishers.truncate(3);
        assert_eq!(gallery_tile_names(&meeting), vec!["Me", "P0", "P1", "P2"]);
    }

    fn sent_priorities(meeting: &Meeting) -> Vec<(usize, openroom_client_media::policy::Priority)> {
        meeting
            .live
            .as_ref()
            .expect("live")
            .handle
            .sent_commands()
            .into_iter()
            .filter_map(|command| match command {
                crate::media::Command::Priority { slot, priority } => Some((slot, priority)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn sync_sends_each_priority_once_and_then_nothing() {
        use openroom_client_media::policy::Priority;
        let mut meeting = gallery_meeting(25, false);
        // First sync on page 0: the nine on the page Visible, the rest Hidden.
        meeting.sync_gallery_priorities();
        let expected: Vec<(usize, Priority)> = (0..25)
            .map(|slot| {
                (
                    slot,
                    if slot < 9 {
                        Priority::Visible
                    } else {
                        Priority::Hidden
                    },
                )
            })
            .collect();
        assert_eq!(sent_priorities(&meeting), expected);
        // A second sync of an unchanged room sends nothing at all.
        meeting.sync_gallery_priorities();
        assert_eq!(sent_priorities(&meeting), expected);
        // Turning the page sends exactly the slots whose visibility flipped:
        // page 0's nine go Hidden, page 1's nine become Visible, the rest
        // were already Hidden and send nothing.
        meeting.live.as_mut().expect("live").gallery_page = 1;
        meeting.sync_gallery_priorities();
        let mut turned = expected.clone();
        turned.extend((0..9).map(|slot| (slot, Priority::Hidden)));
        turned.extend((9..18).map(|slot| (slot, Priority::Visible)));
        assert_eq!(sent_priorities(&meeting), turned);
        meeting.sync_gallery_priorities();
        assert_eq!(sent_priorities(&meeting), turned);
    }

    #[test]
    fn sync_while_presenting_restores_only_the_strip_cameras() {
        use openroom_client_media::policy::Priority;
        let mut meeting = gallery_meeting(25, false);
        meeting.live.as_mut().expect("live").share.presenter = Some("p0".to_string());
        assert!(meeting.is_presenting());
        meeting.sync_gallery_priorities();
        let sent = sent_priorities(&meeting);
        assert_eq!(sent.len(), 25);
        assert!(sent.iter().all(|(slot, priority)| {
            (*slot < meeting::MAX_THUMBS && *priority == Priority::Visible)
                || (*slot >= meeting::MAX_THUMBS && *priority == Priority::Hidden)
        }));
    }
}
