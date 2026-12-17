//! Whiteboard state, pointer handling and drawing for the meeting screen:
//! the desktop half of the canvas engine in `openroom_client_core::canvas`
//! and the wire format in `openroom_proto::canvas`. This module owns what
//! those messages mean on this client — the board mirror in [`WbState`],
//! turning pointer motion into throttled stroke deltas / laser moves and
//! pointer-up into simplified commits, snapshot reassembly, PNG export
//! paths, and the two-layer `iced` canvas program that draws the sheet.
//! Transport (sending the encoded bytes, receiving broadcasts) is
//! `crate::media` + `crate::app`'s canvas handler; this module returns
//! decoded [`CanvasMsg`]s for the app to encode and send, and consumes
//! decoded broadcasts through the core scene's apply APIs. It never
//! reimplements the engine: simplification, hit testing, mapping and
//! rasterisation are the core's.
//!
//! Pages are 0-based here exactly as on the wire (`0..MAX_WHITEBOARD_PAGES`);
//! only labels and export filenames add one for humans.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use iced::mouse;
use iced::widget::canvas;

use openroom_client_core::canvas::{
    BoardState, CanvasObject, CanvasScene, ContentRect, LASER_TTL_MS, LaserTrail, LiveStroke,
    SnapshotAssembler, StrokeFilter, simplify_commit,
};
use openroom_proto::canvas::{
    BoardAction, CanvasMsg, CanvasObjectData, CanvasScope, ClearMode, MAX_TEXT_BYTES,
    MAX_WHITEBOARD_PAGES, NormPoint, ObjectId, StrokeStyle, ToolKind, encode_board_clear,
    encode_board_clear_broadcast, encode_board_control, encode_board_state_broadcast,
    encode_laser_broadcast, encode_laser_move, encode_object_commit,
    encode_object_commit_broadcast, encode_object_erase, encode_object_erase_broadcast,
    encode_resync_request, encode_snapshot_chunk, encode_stroke_delta,
    encode_stroke_delta_broadcast,
};
use openroom_proto::datachannel::{DataChannelKind, sender_id_for_participant};

use crate::app::{App, Message, reaction_now_ms};

/// How often a pointer move may put a stroke delta (or a laser move) on the
/// realtime channel, in milliseconds: 20 ms = 50 Hz, half the display rate.
pub const STROKE_DELTA_THROTTLE_MS: u64 = 20;
/// Minimum spacing between two gap-triggered resync requests, in
/// milliseconds: a burst of out-of-order commits asks once, not per commit.
pub const RESYNC_RATE_LIMIT_MS: u64 = 2_000;

/// How long an optimistic commit may wait for its broadcast echo before it
/// is rolled back and a resync requested.
pub const PENDING_COMMIT_TTL_MS: u64 = 2_000;

/// Cap on pending commits: the SFU's per-peer reliable rate limit makes a
/// larger backlog impossible in practice, and the cap keeps memory flat.
pub const PENDING_COMMITS_MAX: usize = 64;

/// How long a snapshot assembly may stay incomplete before it is dropped
/// and a resync requested: a partial snapshot followed by silence would
/// otherwise leave this client divergent forever.
pub const SNAPSHOT_DEADLINE_MS: u64 = 5_000;
/// Domain byte naming the whiteboard in a canvas resync request
/// (`CanvasMsg::ResyncRequest`), the only domain this build speaks.
pub const RESYNC_DOMAIN_WHITEBOARD: u8 = 1;
/// Eraser reach in normalised units, fed to the core hit test.
pub const ERASER_RADIUS_NORM: f32 = 0.01;
/// Font size (basis points of the sheet) of a text object this client
/// commits from its inline text field.
pub const TEXT_FONT_SIZE_BP: u16 = 220;
/// The toolbar's seven swatches, packed `0xRRGGBBAA` as on the wire.
pub const WB_COLORS: [u32; 7] = [
    0x1118_27FF,
    0xDC26_26FF,
    0xEA58_0CFF,
    0x16A3_4AFF,
    0x2563_EBFF,
    0x9333_EAFF,
    0x6B72_80FF,
];
/// The toolbar's thickness presets (S/M/L) in wire basis points. The wire
/// accepts `15..=400`; a highlighter is drawn wider by its own style, not
/// by a separate preset.
pub const WIDTH_PRESETS_BP: [u16; 3] = [40, 100, 220];

/// The drawing tool the whiteboard toolbar has selected. `Pen`,
/// `Highlighter`, `Arrow`, `Rect` and `Text` commit canvas objects;
/// `Laser` only moves a pointer; `Eraser` erases the topmost hit object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WbTool {
    #[default]
    Pen,
    Highlighter,
    Arrow,
    Rect,
    Text,
    Laser,
    Eraser,
}

impl WbTool {
    /// Every tool, in toolbar order.
    pub const ALL: [WbTool; 7] = [
        WbTool::Pen,
        WbTool::Highlighter,
        WbTool::Arrow,
        WbTool::Rect,
        WbTool::Text,
        WbTool::Laser,
        WbTool::Eraser,
    ];

    /// The wire tool kind for the tools that commit objects, or `None` for
    /// the laser and the eraser, which never do.
    pub fn to_tool_kind(self) -> Option<ToolKind> {
        match self {
            WbTool::Pen => Some(ToolKind::Pen),
            WbTool::Highlighter => Some(ToolKind::Highlighter),
            WbTool::Arrow => Some(ToolKind::Arrow),
            WbTool::Rect => Some(ToolKind::Rect),
            WbTool::Text => Some(ToolKind::Text),
            WbTool::Laser | WbTool::Eraser => None,
        }
    }

    /// The catalogue key naming this tool in the toolbar.
    pub fn label_key(self) -> crate::i18n::K {
        use crate::i18n::K;
        match self {
            WbTool::Pen => K::WbPen,
            WbTool::Highlighter => K::WbHighlighter,
            WbTool::Arrow => K::WbArrow,
            WbTool::Rect => K::WbRect,
            WbTool::Text => K::WbTextTool,
            WbTool::Laser => K::WbLaser,
            WbTool::Eraser => K::WbEraser,
        }
    }
}

/// The inline text being written at `pos`: opened by a click with the Text
/// tool, committed by Enter, cancelled by Esc. While one is up the
/// focused `TextInput` owns the keyboard, so every canvas/reaction
/// shortcut stands down (see [`shortcuts_suppressed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WbTextEdit {
    /// Where the text will land, in normalised sheet coordinates.
    pub pos: NormPoint,
    /// The field's current value (a native `TextInput`, so IME/Unikey
    /// composition works exactly as in the chat composer).
    pub value: String,
}

/// What the whiteboard UI (canvas pointer, toolbar, filmstrip, text field)
/// asks the app to do, carried by `Message::Whiteboard`. Pointer points
/// arrive already mapped through [`ContentRect::screen_to_norm`] by the
/// canvas program, so the app never sees pixels.
#[derive(Clone, Debug)]
pub enum WbMsg {
    /// The dock's or toolbar's whiteboard toggle: open the board (stopping
    /// this client's share first when it presents) or close it.
    Toggle,
    /// A left press on the sheet at a normalised point.
    PointerPressed(NormPoint),
    /// Pointer motion over the sheet; `down` says whether the left button
    /// is held (the canvas program tracks it, motion alone does not draw).
    PointerMoved(NormPoint, bool),
    /// Left release on the sheet at a normalised point.
    PointerReleased(NormPoint),
    /// A toolbar tool was selected.
    Tool(WbTool),
    /// A toolbar colour swatch was selected (`0xRRGGBBAA`).
    Color(u32),
    /// A toolbar thickness preset was selected (wire basis points).
    Width(u16),
    /// The inline text field's value changed.
    TextInput(String),
    /// The inline text field was submitted (Enter): commit the text object.
    TextSubmit,
    /// The inline text field was cancelled (Esc or its Cancel button).
    TextCancel,
    /// Undo the newest live local commit on the active page (Ctrl+Z).
    Undo,
    /// Redo the most recently undone commit (Ctrl+Y / Ctrl+Shift+Z).
    Redo,
    /// Erase every object of this participant on the active page.
    ClearMine,
    /// Erase every object on the active page.
    ClearPage,
    /// Select the previous page.
    PrevPage,
    /// Select the next page (only within the existing page count).
    NextPage,
    /// Select page `page` (0-based) from the filmstrip.
    SelectPage(u8),
    /// Append a new page (the wire caps a board at ten).
    AddPage,
    /// Set whether ordinary participants may draw (owner/host only).
    SetAllowDraw(bool),
    /// Export the active page to a PNG under Downloads and toast its path.
    ExportPng,
    /// Dismiss the export toast.
    DismissToast,
}

/// The whiteboard mirror held by the app: board metadata as last broadcast
/// (or as this client optimistically sent it), the core scene, the toolbar
/// selection, in-progress pointer state, and the two canvas caches.
///
/// The caches live here — behind `Rc`, in the persistent model rather than
/// in a per-view program value — so geometry survives view rebuilds: the
/// committed cache is cleared only on a commit/erase/clear/page-change/
/// snapshot (and by the cache itself on a size change), the live cache on
/// every tick or pointer delta. `Rc<Cache>` because `Cache::clear` and
/// `Cache::draw` both take `&self`.
pub struct WbState {
    /// Whether the board sheet is showing. The server's board state is
    /// authoritative: a broadcast `open:false` closes it from under us.
    pub open: bool,
    /// The active page, 0-based as on the wire.
    pub active_page: u8,
    /// How many pages the board holds (`1..=MAX_WHITEBOARD_PAGES`).
    pub page_count: u8,
    /// Whether ordinary participants may draw, per the last broadcast (or
    /// this client's optimistic toggle).
    pub allow_draw: bool,
    /// The board owner's sender id, per the last broadcast (`0` until one
    /// arrives; no participant's FNV id is 0 in practice).
    pub owner_id: u64,
    /// The board revision as last broadcast or applied locally.
    pub revision: u64,
    /// The core scene: committed pages, undo history, live strokes, lasers.
    pub scene: CanvasScene,
    /// The toolbar's selected tool.
    pub tool: WbTool,
    /// The toolbar's selected colour, packed `0xRRGGBBAA`.
    pub color_rgba: u32,
    /// The toolbar's selected stroke width in wire basis points.
    pub width_bp: u16,
    /// The inline text edit in progress, if the Text tool opened one.
    pub text_edit: Option<WbTextEdit>,
    /// The last export's outcome line (the full PNG path on success),
    /// shown as a toast until dismissed.
    pub export_toast: Option<String>,
    /// Next per-author sequence this client allocates for its own commits
    /// and in-flight strokes. Monotonic for the process; authorship (the
    /// FNV sender id) keeps concurrent allocators collision-free.
    pub next_local_seq: u32,
    /// The live sample filter for the stroke being drawn.
    pub filter: StrokeFilter,
    /// Filtered points of the local stroke in progress (all of them; the
    /// wire delta carries only the since-last-send tail).
    pub stroke_points: Vec<NormPoint>,
    /// The sequence allocated for the stroke in progress, if any.
    pub active_seq: Option<u32>,
    /// The page the stroke in progress started on (its commit lands there
    /// even if the active page changes mid-stroke).
    pub stroke_page: u8,
    /// Arrow/Rect drag start, while a shape preview is up.
    pub shape_start: Option<NormPoint>,
    /// The newest pointer position over the sheet (shape preview end).
    pub last_pointer: Option<NormPoint>,
    /// Kept points not yet put on the realtime channel.
    pub pending_delta: Vec<NormPoint>,
    /// When the last stroke delta went out (throttle stamp).
    pub last_delta_ms: u64,
    /// When the last laser move went out (throttle stamp).
    pub last_laser_ms: u64,
    /// Per-sender laser sequence for this client's own trail (the SFU
    /// stamps the authoritative one on broadcast; ours only orders the
    /// local preview).
    pub laser_seq: u32,
    /// When the last gap-triggered resync request went out.
    pub last_resync_ms: Option<u64>,
    /// The newest board revision folded in from any broadcast: the gap
    /// detector's baseline (`revision > last_seen + 1` means a miss).
    pub last_seen_revision: u64,
    /// Snapshot chunk reassembly for late joiners.
    pub snapshot: SnapshotAssembler,
    /// When the in-flight snapshot assembly started, in ms. While set, the
    /// ticker stays alive so an incomplete snapshot expires and resyncs.
    pub snapshot_started_ms: Option<u64>,
    /// Locally committed objects awaiting their broadcast echo, stamped in
    /// ms (0 until the first tick stamps them). Bounded
    /// ([`PENDING_COMMITS_MAX`]); an entry past
    /// [`PENDING_COMMIT_TTL_MS`] is rolled back and resynced.
    pub pending_commits: std::collections::HashMap<ObjectId, u64>,
    /// Committed-sheet geometry cache (see the type docs).
    pub committed_cache: Rc<canvas::Cache>,
    /// Live-overlay geometry cache (see the type docs).
    pub live_cache: Rc<canvas::Cache>,
    /// The whiteboard ticker: present only while something needs the clock
    /// (a live stroke, a laser trail, an unconfirmed optimistic commit or an
    /// incomplete snapshot assembly), mirroring the reaction ticker's gating.
    pub wb_ticker: Option<crate::grid::Ticker>,
}

impl Default for WbState {
    fn default() -> Self {
        Self {
            open: false,
            active_page: 0,
            page_count: 1,
            allow_draw: true,
            owner_id: 0,
            revision: 0,
            scene: CanvasScene::with_local_author(CanvasScope::Whiteboard { page: 0 }, 0),
            tool: WbTool::Pen,
            color_rgba: WB_COLORS[0],
            width_bp: WIDTH_PRESETS_BP[1],
            text_edit: None,
            export_toast: None,
            next_local_seq: 1,
            filter: StrokeFilter::new(),
            stroke_points: Vec::new(),
            active_seq: None,
            stroke_page: 0,
            shape_start: None,
            last_pointer: None,
            pending_delta: Vec::new(),
            last_delta_ms: 0,
            last_laser_ms: 0,
            laser_seq: 0,
            last_resync_ms: None,
            last_seen_revision: 0,
            snapshot: SnapshotAssembler::new(),
            snapshot_started_ms: None,
            pending_commits: std::collections::HashMap::new(),
            committed_cache: Rc::new(canvas::Cache::new()),
            live_cache: Rc::new(canvas::Cache::new()),
            wb_ticker: None,
        }
    }
}

impl WbState {
    /// The local author id (this participant's FNV sender id), if set.
    pub fn local_author(&self) -> u64 {
        self.scene.local_author().unwrap_or(0)
    }

    /// Record this participant's sender id as the scene's local author, so
    /// undo/history bookkeeping attributes commits correctly. Idempotent;
    /// called on demand from the seated id.
    pub fn set_local_author(&mut self, author: u64) {
        self.scene.set_local_author(author);
    }

    /// The scope of the active page.
    pub fn scope(&self) -> CanvasScope {
        CanvasScope::Whiteboard {
            page: self.active_page,
        }
    }

    /// Whether this participant may draw right now: the board is open and
    /// either the room allows participant drawing, the board has no owner
    /// (a departed owner must not trap it), or this participant is the
    /// owner. This mirrors the SFU's predicate exactly; host/co-host roles
    /// are not board privileges because the media plane has no roster to
    /// check them against.
    pub fn can_draw(&self) -> bool {
        self.open && (self.allow_draw || self.owner_id == 0 || self.owner_id == self.local_author())
    }

    /// The stroke style the toolbar selection produces. A highlighter's
    /// colour is forced translucent (alpha `0x73` when the swatch is opaque)
    /// so overlapping passes blend instead of painting over.
    pub fn stroke_style(&self) -> StrokeStyle {
        let mut color_rgba = self.color_rgba;
        if self.tool == WbTool::Highlighter && color_rgba & 0xFF == 0xFF {
            color_rgba = (color_rgba & !0xFF) | 0x73;
        }
        StrokeStyle {
            color_rgba,
            width_bp: self.width_bp.clamp(15, 400),
        }
    }

    /// Remember an optimistic commit so its echo can confirm it (or its
    /// silence expire it). The stamp is 0 until the next tick, so callers do
    /// not need a clock. At the cap an arbitrary entry is dropped (the map is
    /// unordered): a dropped id is simply never rolled back, which the SFU's
    /// rate limit makes unreachable in practice.
    pub fn note_pending_commit(&mut self, id: ObjectId) {
        if self.pending_commits.len() >= PENDING_COMMITS_MAX
            && let Some((&victim, _)) = self.pending_commits.iter().next()
        {
            self.pending_commits.remove(&victim);
        }
        self.pending_commits.insert(id, 0);
    }

    /// The echo arrived: stop tracking the optimistic commit.
    pub fn confirm_pending_commit(&mut self, id: ObjectId) {
        self.pending_commits.remove(&id);
    }

    /// Pending commits past their deadline (the first tick stamps them, then
    /// [`PENDING_COMMIT_TTL_MS`] runs out). Each returned id is removed from
    /// the map: the caller rolls the object back and resyncs.
    pub fn expired_pending_commits(&mut self, now_ms: u64) -> Vec<ObjectId> {
        let mut expired = Vec::new();
        for (id, at) in self.pending_commits.iter_mut() {
            if *at == 0 {
                *at = now_ms;
            } else if now_ms.saturating_sub(*at) >= PENDING_COMMIT_TTL_MS {
                expired.push(*id);
            }
        }
        for id in &expired {
            self.pending_commits.remove(id);
        }
        expired
    }

    /// Whether an incomplete snapshot is past its deadline; clears the stamp
    /// so the caller can reset the assembly and resync.
    pub fn take_expired_snapshot(&mut self, now_ms: u64) -> bool {
        match self.snapshot_started_ms {
            Some(started) if now_ms.saturating_sub(started) >= SNAPSHOT_DEADLINE_MS => {
                self.snapshot_started_ms = None;
                true
            }
            _ => false,
        }
    }

    /// Allocate the next local sequence for a commit or in-flight stroke.
    pub fn alloc_seq(&mut self) -> u32 {
        let seq = self.next_local_seq;
        self.next_local_seq = self.next_local_seq.wrapping_add(1).max(1);
        seq
    }

    /// Drop the committed-sheet geometry (commit/erase/clear/page-change/
    /// snapshot/resize are the only causes; a resize also misses by size).
    pub fn invalidate_committed(&self) {
        self.committed_cache.clear();
    }

    /// Drop the live-overlay geometry (per tick and per pointer delta).
    pub fn invalidate_live(&self) {
        self.live_cache.clear();
    }

    /// Sync the metadata mirror from the scene after a scene mutation that
    /// carries no broadcast fields of its own (a commit on a new page grows
    /// the page list). `open`/`allow_draw`/`owner_id` are deliberately not
    /// synced here: they mirror broadcast or optimistic-toggle values, and
    /// the scene's copies would lag an optimistic toggle by a round trip.
    pub fn sync_from_scene(&mut self) {
        self.active_page = self.scene.active_page();
        self.page_count = self.scene.page_count().min(usize::from(u8::MAX)) as u8;
        self.revision = self.scene.revision();
        if self.revision > self.last_seen_revision {
            self.last_seen_revision = self.revision;
        }
    }
}

/// Whether this client may open the board right now, from the app's facts:
/// another peer is presenting. The dock draws its whiteboard control
/// disabled with a cue on exactly this predicate - the server refuses
/// `Open` while any screen is authorized, for every peer (this client stops
/// its own share before opening, so its own presentation is not a block).
pub fn open_blocked(app: &App) -> bool {
    if app.wb.open {
        return false;
    }
    let Some(meeting) = &app.meeting else {
        return false;
    };
    let Some(live) = &meeting.live else {
        return false;
    };
    let Some(presenter) = &live.share.presenter else {
        return false;
    };
    Some(presenter.as_str()) != app.me()
}

/// Whether this client is privileged on the board: the board owner per the
/// last board-state broadcast. Host/co-host roles are deliberately not
/// included: the SFU has no roster and would refuse what the client allowed.
pub fn is_privileged(app: &App) -> bool {
    let Some(me) = app.me() else {
        return false;
    };
    app.wb.owner_id != 0 && app.wb.owner_id == sender_id_for_participant(me)
}

/// Whether the whiteboard clock must run at `now_ms`: any live stroke,
/// any active laser, an unconfirmed optimistic commit, or an incomplete
/// snapshot assembly (the ticker is the only clock that can expire the last
/// two when no further traffic arrives). The ticker's start/stop gate
/// (mirroring the reaction ticker): idle boards pay no tick at all.
pub fn wb_ticker_needed(wb: &WbState, now_ms: u64) -> bool {
    wb.scene.has_active_lasers(now_ms)
        || wb.scene.has_live_strokes(now_ms)
        // The ticker is also the only clock that can expire an unconfirmed
        // optimistic commit or an incomplete snapshot when no further
        // traffic arrives, so it runs while either exists.
        || !wb.pending_commits.is_empty()
        || wb.snapshot_started_ms.is_some()
}

/// Whether a stroke delta may go out at `now_ms` given the last send stamp:
/// at most one per [`STROKE_DELTA_THROTTLE_MS`] window.
pub fn should_send_delta(last_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(last_ms) >= STROKE_DELTA_THROTTLE_MS
}

/// Whether a broadcast `revision` jumped past the baseline: the client
/// missed at least one revision and should ask for a resync.
pub fn revision_gap(last_seen: u64, revision: u64) -> bool {
    revision > last_seen.saturating_add(1)
}

/// Whether a gap-triggered resync may go out at `now_ms`: at most one per
/// [`RESYNC_RATE_LIMIT_MS`] window (the channel-ready resync is gated by
/// the transition instead, not by this).
pub fn resync_allowed(last_resync_ms: Option<u64>, now_ms: u64) -> bool {
    last_resync_ms.is_none_or(|last| now_ms.saturating_sub(last) >= RESYNC_RATE_LIMIT_MS)
}

/// Whether canvas/reaction keyboard shortcuts stand down: while the inline
/// text field is editing, it owns the keyboard (its Enter commits, its Esc
/// cancels, and its letters — IME composition included — are text, never
/// undo/redo/reaction digits/talk).
pub fn shortcuts_suppressed(text_editing: bool) -> bool {
    text_editing
}

/// Map a sheet-local pixel point (relative to the canvas widget's top-left)
/// to a normalised point through the fitted 16:9 [`ContentRect`]: `None` in
/// the letterbox margins, exactly as the core refuses them.
#[cfg(test)]
pub fn screen_to_norm(w_px: f32, h_px: f32, px: f32, py: f32) -> Option<NormPoint> {
    ContentRect::whiteboard(w_px, h_px).screen_to_norm(px, py)
}

/// The packed `0xRRGGBBAA` colour as an `iced` colour (toolbar swatches and
/// canvas strokes share this one unpacking).
pub fn color_from_rgba(rgba: u32) -> iced::Color {
    iced::Color::from_rgba(
        ((rgba >> 24) & 0xFF) as f32 / 255.0,
        ((rgba >> 16) & 0xFF) as f32 / 255.0,
        ((rgba >> 8) & 0xFF) as f32 / 255.0,
        (rgba & 0xFF) as f32 / 255.0,
    )
}

/// Encode one outgoing canvas message with its channel: realtime for laser
/// moves and stroke deltas, reliable for everything else. The broadcast
/// variants are encoded correctly too (a client never sends them, but the
/// match stays total rather than dropping one on the floor).
pub fn encode_outgoing(msg: &CanvasMsg) -> (DataChannelKind, Vec<u8>) {
    match msg {
        CanvasMsg::LaserMove { scope, x, y } => {
            (DataChannelKind::Realtime, encode_laser_move(*scope, *x, *y))
        }
        CanvasMsg::LaserBroadcast {
            scope,
            sender_id,
            seq,
            x,
            y,
        } => (
            DataChannelKind::Realtime,
            encode_laser_broadcast(*scope, *sender_id, *seq, *x, *y),
        ),
        CanvasMsg::StrokeDelta {
            scope,
            local_seq,
            tool,
            style,
            is_start,
            points,
        } => (
            DataChannelKind::Realtime,
            encode_stroke_delta(*scope, *local_seq, *tool, *style, *is_start, points),
        ),
        CanvasMsg::StrokeDeltaBroadcast {
            scope,
            author,
            local_seq,
            tool,
            style,
            is_start,
            points,
        } => (
            DataChannelKind::Realtime,
            encode_stroke_delta_broadcast(
                *scope, *author, *local_seq, *tool, *style, *is_start, points,
            ),
        ),
        CanvasMsg::ResyncRequest { domain } => {
            (DataChannelKind::Reliable, encode_resync_request(*domain))
        }
        CanvasMsg::BoardControl { action } => {
            (DataChannelKind::Reliable, encode_board_control(*action))
        }
        CanvasMsg::BoardStateBroadcast {
            open,
            active_page,
            page_count,
            owner_id,
            allow_participants_draw,
            revision,
        } => (
            DataChannelKind::Reliable,
            encode_board_state_broadcast(
                *open,
                *active_page,
                *page_count,
                *owner_id,
                *allow_participants_draw,
                *revision,
            ),
        ),
        CanvasMsg::ObjectCommit {
            scope,
            local_seq,
            data,
        } => (
            DataChannelKind::Reliable,
            encode_object_commit(*scope, *local_seq, data),
        ),
        CanvasMsg::ObjectCommitBroadcast {
            scope,
            author,
            local_seq,
            z_order,
            revision,
            data,
        } => (
            DataChannelKind::Reliable,
            encode_object_commit_broadcast(*scope, *author, *local_seq, *z_order, *revision, data),
        ),
        CanvasMsg::ObjectErase {
            scope,
            target_author,
            target_seq,
        } => (
            DataChannelKind::Reliable,
            encode_object_erase(*scope, *target_author, *target_seq),
        ),
        CanvasMsg::ObjectEraseBroadcast {
            scope,
            target_author,
            target_seq,
            revision,
        } => (
            DataChannelKind::Reliable,
            encode_object_erase_broadcast(*scope, *target_author, *target_seq, *revision),
        ),
        CanvasMsg::BoardClear { scope, clear_mode } => (
            DataChannelKind::Reliable,
            encode_board_clear(*scope, *clear_mode),
        ),
        CanvasMsg::BoardClearBroadcast {
            scope,
            clear_mode,
            actor_id,
            revision,
        } => (
            DataChannelKind::Reliable,
            encode_board_clear_broadcast(*scope, *clear_mode, *actor_id, *revision),
        ),
        CanvasMsg::BoardSnapshotChunk {
            snapshot_id,
            revision,
            chunk_idx,
            total_chunks,
            payload,
        } => (
            DataChannelKind::Reliable,
            encode_snapshot_chunk(*snapshot_id, *revision, *chunk_idx, *total_chunks, payload),
        ),
    }
}

/// Record a local commit in the scene (history + an optimistic insert so
/// the stroke does not flicker between pointer-up and the SFU's echo, whose
/// real z-order/revision then replaces it by id) and return the wire
/// message to send. The optimistic z-order sits above everything committed
/// so far; the echo's insertion by id moves it to its true stacking spot.
fn commit_local(wb: &mut WbState, page: u8, local_seq: u32, data: CanvasObjectData) -> CanvasMsg {
    let id = ObjectId {
        author: wb.local_author(),
        local_seq,
    };
    // History is recorded when the broadcast echo lands (app.rs), the core
    // contract: an optimistic entry the SFU never confirms must not consume
    // undo depth.
    let z_order = wb.scene.revision().saturating_add(1);
    wb.scene
        .apply_commit_broadcast_on_page(page, id, z_order, wb.scene.revision(), data.clone());
    wb.note_pending_commit(id);
    wb.invalidate_committed();
    wb.invalidate_live();
    wb.sync_from_scene();
    tracing::debug!(page, seq = local_seq, "whiteboard object commit sent");
    CanvasMsg::ObjectCommit {
        scope: CanvasScope::Whiteboard { page },
        local_seq,
        data,
    }
}

/// Erase the topmost object hit at `p` on the active page (the core's
/// reverse-z hit test), removing it locally at once — the echoed erase
/// broadcast then finds nothing — and return the wire erase to send.
fn erase_at(wb: &mut WbState, p: NormPoint) -> Vec<CanvasMsg> {
    match wb.scene.topmost_at(p, ERASER_RADIUS_NORM) {
        Some(id) => {
            wb.scene.apply_erase_broadcast(id);
            wb.invalidate_committed();
            tracing::debug!(
                author = id.author,
                seq = id.local_seq,
                "whiteboard object erase sent"
            );
            vec![CanvasMsg::ObjectErase {
                scope: wb.scope(),
                target_author: id.author,
                target_seq: id.local_seq,
            }]
        }
        None => Vec::new(),
    }
}

/// Drain the pending live points as stroke-delta messages, chunked to the
/// wire's per-delta point cap (the throttle keeps chunks small in practice;
/// a stall between sends can still accumulate past one chunk).
fn drain_deltas(wb: &mut WbState, is_start: bool) -> Vec<CanvasMsg> {
    let Some(seq) = wb.active_seq else {
        wb.pending_delta.clear();
        return Vec::new();
    };
    let tool = wb.tool.to_tool_kind().unwrap_or(ToolKind::Pen);
    let style = wb.stroke_style();
    let scope = CanvasScope::Whiteboard {
        page: wb.stroke_page,
    };
    let pending = std::mem::take(&mut wb.pending_delta);
    let mut out = Vec::new();
    let mut first = true;
    for chunk in pending.chunks(64) {
        out.push(CanvasMsg::StrokeDelta {
            scope,
            local_seq: seq,
            tool,
            style,
            is_start: is_start && first,
            points: chunk.to_vec(),
        });
        first = false;
    }
    out
}

/// One laser move at `p`: feeds the local trail (so the dot shows before
/// the round trip) and returns the wire move to send.
fn laser_move(wb: &mut WbState, p: NormPoint, now_ms: u64) -> Vec<CanvasMsg> {
    wb.laser_seq = wb.laser_seq.wrapping_add(1);
    wb.scene
        .feed_laser(wb.local_author(), wb.laser_seq, p, now_ms);
    wb.invalidate_live();
    vec![CanvasMsg::LaserMove {
        scope: wb.scope(),
        x: p.x,
        y: p.y,
    }]
}

/// A left press on the sheet. The Text tool is handled by the app (it opens
/// the inline editor rather than drawing), so this returns nothing for it.
/// The caller has already checked [`WbState::can_draw`].
pub fn pointer_pressed(wb: &mut WbState, p: NormPoint, now_ms: u64) -> Vec<CanvasMsg> {
    if !wb.open {
        return Vec::new();
    }
    wb.last_pointer = Some(p);
    match wb.tool {
        WbTool::Pen | WbTool::Highlighter => {
            let seq = wb.alloc_seq();
            wb.active_seq = Some(seq);
            wb.stroke_page = wb.active_page;
            wb.filter.reset();
            wb.stroke_points.clear();
            wb.pending_delta.clear();
            wb.shape_start = None;
            if let Some(kept) = wb.filter.feed(p) {
                wb.stroke_points.push(kept);
                wb.pending_delta.push(kept);
            }
            wb.last_delta_ms = now_ms;
            let tool = wb.tool.to_tool_kind().unwrap_or(ToolKind::Pen);
            wb.scene.feed_live_stroke(
                wb.local_author(),
                seq,
                tool,
                wb.stroke_style(),
                &wb.pending_delta.clone(),
                true,
                now_ms,
            );
            wb.invalidate_live();
            drain_deltas(wb, true)
        }
        WbTool::Arrow | WbTool::Rect => {
            wb.shape_start = Some(p);
            wb.active_seq = None;
            wb.invalidate_live();
            Vec::new()
        }
        WbTool::Eraser => erase_at(wb, p),
        WbTool::Laser => {
            wb.last_laser_ms = now_ms;
            laser_move(wb, p, now_ms)
        }
        WbTool::Text => Vec::new(),
    }
}

/// Pointer motion over the sheet. Freehand points pass the
/// [`StrokeFilter`] into the local stroke and the scene's live preview;
/// the wire delta is throttled to [`should_send_delta`]. The first moved
/// sample at/after the window carries every kept point since the last send.
pub fn pointer_moved(wb: &mut WbState, p: NormPoint, down: bool, now_ms: u64) -> Vec<CanvasMsg> {
    if !wb.open {
        return Vec::new();
    }
    wb.last_pointer = Some(p);
    match wb.tool {
        WbTool::Pen | WbTool::Highlighter => {
            if !down || wb.active_seq.is_none() {
                return Vec::new();
            }
            let Some(kept) = wb.filter.feed(p) else {
                return Vec::new();
            };
            wb.stroke_points.push(kept);
            wb.pending_delta.push(kept);
            let seq = wb.active_seq.expect("checked above");
            let tool = wb.tool.to_tool_kind().unwrap_or(ToolKind::Pen);
            wb.scene.feed_live_stroke(
                wb.local_author(),
                seq,
                tool,
                wb.stroke_style(),
                &[kept],
                false,
                now_ms,
            );
            wb.invalidate_live();
            if should_send_delta(wb.last_delta_ms, now_ms) && !wb.pending_delta.is_empty() {
                wb.last_delta_ms = now_ms;
                drain_deltas(wb, false)
            } else {
                Vec::new()
            }
        }
        WbTool::Arrow | WbTool::Rect => {
            if down && wb.shape_start.is_some() {
                wb.invalidate_live();
            }
            Vec::new()
        }
        WbTool::Eraser => {
            if down {
                erase_at(wb, p)
            } else {
                Vec::new()
            }
        }
        WbTool::Laser => {
            if should_send_delta(wb.last_laser_ms, now_ms) {
                wb.last_laser_ms = now_ms;
                laser_move(wb, p, now_ms)
            } else {
                Vec::new()
            }
        }
        WbTool::Text => Vec::new(),
    }
}

/// Left release on the sheet: a freehand stroke is simplified
/// ([`simplify_commit`]) and committed, a shape drag commits its arrow or
/// rectangle between the drag corners, and the laser/eraser/text tools end
/// quietly. A zero-length shape commits nothing.
pub fn pointer_released(wb: &mut WbState, p: NormPoint, now_ms: u64) -> Vec<CanvasMsg> {
    let _ = now_ms;
    if !wb.open {
        return Vec::new();
    }
    wb.last_pointer = Some(p);
    match wb.tool {
        WbTool::Pen | WbTool::Highlighter => {
            let Some(seq) = wb.active_seq.take() else {
                return Vec::new();
            };
            if let Some(kept) = wb.filter.feed(p)
                && wb.stroke_points.last().copied() != Some(kept)
            {
                wb.stroke_points.push(kept);
            }
            let points = simplify_commit(&wb.stroke_points);
            let tool = wb.tool.to_tool_kind().unwrap_or(ToolKind::Pen);
            let style = wb.stroke_style();
            let page = wb.stroke_page;
            wb.stroke_points.clear();
            wb.pending_delta.clear();
            wb.filter.reset();
            if points.is_empty() {
                wb.invalidate_live();
                return Vec::new();
            }
            vec![commit_local(
                wb,
                page,
                seq,
                CanvasObjectData::Freehand {
                    tool,
                    style,
                    points,
                },
            )]
        }
        WbTool::Arrow | WbTool::Rect => {
            let Some(start) = wb.shape_start.take() else {
                return Vec::new();
            };
            wb.invalidate_live();
            if start == p {
                return Vec::new();
            }
            let seq = wb.alloc_seq();
            let style = wb.stroke_style();
            let page = wb.active_page;
            let data = if wb.tool == WbTool::Arrow {
                CanvasObjectData::Arrow {
                    style,
                    start,
                    end: p,
                }
            } else {
                CanvasObjectData::Rect {
                    style,
                    min: NormPoint {
                        x: start.x.min(p.x),
                        y: start.y.min(p.y),
                    },
                    max: NormPoint {
                        x: start.x.max(p.x),
                        y: start.y.max(p.y),
                    },
                }
            };
            vec![commit_local(wb, page, seq, data)]
        }
        WbTool::Eraser | WbTool::Laser | WbTool::Text => Vec::new(),
    }
}

/// Commit the inline text edit (Enter): the trimmed value becomes a Text
/// object at the click position, within the wire's size/control rules.
/// Empty or illegal values cancel quietly. Takes the edit either way —
/// submitting or cancelling both close the field.
pub fn commit_text_edit(wb: &mut WbState) -> Option<CanvasMsg> {
    let edit = wb.text_edit.take()?;
    let text = edit.value.trim().to_string();
    if text.is_empty()
        || text.len() > MAX_TEXT_BYTES
        || text.chars().any(|c| c.is_control() && c != '\n')
    {
        return None;
    }
    let seq = wb.alloc_seq();
    let page = wb.active_page;
    Some(commit_local(
        wb,
        page,
        seq,
        CanvasObjectData::Text {
            color_rgba: wb.color_rgba,
            font_size_bp: TEXT_FONT_SIZE_BP,
            pos: edit.pos,
            text,
        },
    ))
}

/// Undo the newest live local commit on the active page: the core removes
/// it locally and hands back the erase to send (the echoed broadcast finds
/// nothing). `None` when nothing live remains to undo.
pub fn undo(wb: &mut WbState) -> Option<CanvasMsg> {
    let request = wb.scene.undo()?;
    wb.invalidate_committed();
    wb.sync_from_scene();
    tracing::debug!(
        author = request.target.author,
        seq = request.target.local_seq,
        "whiteboard undo (erase sent)"
    );
    Some(CanvasMsg::ObjectErase {
        scope: wb.scope(),
        target_author: request.target.author,
        target_seq: request.target.local_seq,
    })
}

/// Redo the most recently undone commit on the active page, re-committed
/// under a fresh local sequence as the core contract requires.
pub fn redo(wb: &mut WbState) -> Option<CanvasMsg> {
    let data = wb.scene.redo_data()?;
    let seq = wb.alloc_seq();
    let page = wb.active_page;
    Some(commit_local(wb, page, seq, data))
}

/// Clear objects on the active page (mine, or the whole page), applied
/// locally at once like [`erase_at`]; the broadcast confirms it for peers.
pub fn clear(wb: &mut WbState, clear_mode: ClearMode) -> CanvasMsg {
    wb.scene.apply_clear(clear_mode, wb.local_author());
    wb.invalidate_committed();
    wb.sync_from_scene();
    tracing::debug!(mode = ?clear_mode, "whiteboard clear sent");
    CanvasMsg::BoardClear {
        scope: wb.scope(),
        clear_mode,
    }
}

/// Select page `page` (0-based) if it exists: locally at once, with the
/// control for the server to broadcast. The committed cache is dropped
/// because the sheet's page changed.
pub fn select_page(wb: &mut WbState, page: u8) -> Option<CanvasMsg> {
    if page >= wb.page_count || !wb.scene.select_page(page) {
        return None;
    }
    wb.active_page = page;
    wb.invalidate_committed();
    wb.invalidate_live();
    Some(CanvasMsg::BoardControl {
        action: BoardAction::SelectPage { page },
    })
}

/// Append a page (the wire caps a board at [`MAX_WHITEBOARD_PAGES`]),
/// selecting it locally at once.
pub fn add_page(wb: &mut WbState) -> Option<CanvasMsg> {
    if wb.page_count >= MAX_WHITEBOARD_PAGES {
        return None;
    }
    let new_page = wb.scene.add_page()?;
    wb.active_page = new_page;
    wb.invalidate_committed();
    wb.invalidate_live();
    wb.sync_from_scene();
    Some(CanvasMsg::BoardControl {
        action: BoardAction::AddPage,
    })
}

/// Forget any in-progress pointer state (board closed, page views switched
/// under a stroke, text opened): the next press starts clean.
pub fn cancel_drawing(wb: &mut WbState) {
    wb.active_seq = None;
    wb.shape_start = None;
    wb.stroke_points.clear();
    wb.pending_delta.clear();
    wb.filter.reset();
    wb.invalidate_live();
}

/// Parse one assembled snapshot payload: a stream of `u16` little-endian
/// length-prefixed complete canvas messages (the SFU's framing — a
/// `BoardStateBroadcast` first, then one `ObjectCommitBroadcast` per
/// object). Every frame is decoded on the reliable channel with the exact
/// canvas decoder; a truncated prefix, a truncated frame or an undecodable
/// frame refuses the whole stream.
pub fn parse_snapshot_stream(payload: &[u8]) -> Result<Vec<CanvasMsg>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < payload.len() {
        if pos + 2 > payload.len() {
            return Err(format!(
                "snapshot stream truncated at length prefix ({pos})"
            ));
        }
        let len = usize::from(u16::from_le_bytes([payload[pos], payload[pos + 1]]));
        pos += 2;
        if pos + len > payload.len() {
            return Err(format!("snapshot frame truncated: {len} bytes at {pos}"));
        }
        let frame = &payload[pos..pos + len];
        pos += len;
        let msg = openroom_proto::canvas::decode(DataChannelKind::Reliable, frame)
            .map_err(|e| format!("snapshot frame undecodable: {e:?}"))?;
        out.push(msg);
    }
    Ok(out)
}

/// Apply one assembled snapshot payload to the board: parse the framed
/// stream, group its commit broadcasts by their scope page, and replace
/// the scene through the core's snapshot API (which refuses a snapshot
/// older than the current revision). The board-state frame's metadata
/// (open, owner, allow-draw, page count, active page) is mirrored onto
/// [`WbState`] afterwards. Returns whether the snapshot was accepted.
pub fn apply_snapshot_payload(wb: &mut WbState, payload: &[u8]) -> Result<bool, String> {
    let msgs = parse_snapshot_stream(payload)?;
    let mut state: Option<(bool, u8, u8, u64, bool, u64)> = None;
    let mut pages: Vec<Vec<CanvasObject>> = Vec::new();
    for msg in &msgs {
        match msg {
            CanvasMsg::BoardStateBroadcast {
                open,
                active_page,
                page_count,
                owner_id,
                allow_participants_draw,
                revision,
            } => {
                state = Some((
                    *open,
                    *active_page,
                    *page_count,
                    *owner_id,
                    *allow_participants_draw,
                    *revision,
                ));
            }
            CanvasMsg::ObjectCommitBroadcast {
                scope,
                author,
                local_seq,
                z_order,
                revision,
                data,
            } => {
                let page = match scope {
                    CanvasScope::Whiteboard { page } => *page,
                    CanvasScope::ScreenAnnotation { .. } => 0,
                };
                let idx = usize::from(page);
                while pages.len() <= idx {
                    pages.push(Vec::new());
                }
                pages[idx].push(CanvasObject {
                    id: ObjectId {
                        author: *author,
                        local_seq: *local_seq,
                    },
                    z_order: *z_order,
                    revision: *revision,
                    data: data.clone(),
                });
            }
            other => {
                return Err(format!("unexpected message in snapshot stream: {other:?}"));
            }
        }
    }
    let Some((open, active_page, page_count, owner_id, allow, revision)) = state else {
        return Err("snapshot stream has no board-state frame".to_string());
    };
    while pages.len() < usize::from(page_count) {
        pages.push(Vec::new());
    }
    let applied = wb.scene.apply_board_snapshot(BoardState {
        revision,
        active_page,
        pages,
    });
    if !applied {
        return Ok(false);
    }
    // The snapshot API carries objects/revision/active-page; the state
    // frame's remaining metadata rides the board-state apply on top.
    wb.scene
        .apply_board_state(open, active_page, page_count, owner_id, allow, revision);
    wb.open = open;
    wb.allow_draw = allow;
    wb.owner_id = owner_id;
    wb.sync_from_scene();
    wb.snapshot.reset();
    wb.invalidate_committed();
    wb.invalidate_live();
    tracing::debug!(revision, "whiteboard snapshot applied");
    Ok(true)
}

/// The export file name for `page` (0-based) at `unix_ms`:
/// `whiteboard-page{N}-{unix_ms}.png` with the human 1-based page number.
pub fn export_filename(page: u8, unix_ms: u64) -> String {
    format!("whiteboard-page{}-{unix_ms}.png", page + 1)
}

/// The full export path under `profile` (the user's profile directory):
/// `<profile>/Downloads/OpenRoom/whiteboard-page{N}-{unix_ms}.png`.
pub fn export_path_for(profile: &Path, page: u8, unix_ms: u64) -> PathBuf {
    profile
        .join("Downloads")
        .join("OpenRoom")
        .join(export_filename(page, unix_ms))
}

/// This machine's user profile directory (`%USERPROFILE%`, falling back to
/// `$HOME`, then the current directory for a stripped environment).
pub fn user_profile_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Milliseconds since the Unix epoch (export file naming).
pub fn unix_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The canvas widget's pointer state, persisted by iced's widget tree
/// across views (the program value itself is rebuilt per view): whether
/// the left button is down, which motion messages carry.
#[derive(Default)]
pub struct WbPointerState {
    down: bool,
}

/// One drawn sheet: the committed objects and live overlay as owned
/// snapshots taken at view time, drawn through the model's two persistent
/// caches. The committed layer is rebuilt only when a cache miss forces it
/// (a clear from a commit/erase/clear/page-change/snapshot, or a new
/// size); the live layer is cleared by the app per tick/delta.
pub struct WhiteboardProgram {
    /// Committed-sheet geometry cache, shared with the model.
    pub committed_cache: Rc<canvas::Cache>,
    /// Live-overlay geometry cache, shared with the model.
    pub live_cache: Rc<canvas::Cache>,
    /// Committed objects of the active page, in z-order.
    objects: Vec<CanvasObjectData>,
    /// In-flight strokes of every peer (this client's own included while
    /// it draws), as the scene holds them.
    live_strokes: Vec<LiveStroke>,
    /// Laser trails by sender, as the scene holds them.
    lasers: Vec<LaserTrail>,
    /// The local Arrow/Rect drag preview (`tool`, `style`, start, current).
    shape_preview: Option<(ToolKind, StrokeStyle, NormPoint, NormPoint)>,
    /// The model clock for laser fading (the app's monotonic ms).
    now_ms: u64,
}

impl WhiteboardProgram {
    /// Snapshot the draw lists out of the model. Called per view; the
    /// caches are the model's own arcs, so geometry persists across the
    /// snapshots and only the data lists are refreshed.
    pub fn from_state(wb: &WbState) -> Self {
        let shape_preview = match (wb.shape_start, wb.last_pointer) {
            (Some(start), Some(end)) if matches!(wb.tool, WbTool::Arrow | WbTool::Rect) => wb
                .tool
                .to_tool_kind()
                .map(|tool| (tool, wb.stroke_style(), start, end)),
            _ => None,
        };
        Self {
            committed_cache: Rc::clone(&wb.committed_cache),
            live_cache: Rc::clone(&wb.live_cache),
            objects: wb
                .scene
                .objects_in_z_order()
                .iter()
                .map(|object| object.data.clone())
                .collect(),
            live_strokes: wb.scene.live_strokes.values().cloned().collect(),
            lasers: wb.scene.lasers.values().cloned().collect(),
            shape_preview,
            now_ms: reaction_now_ms(),
        }
    }
}

fn norm_to_point(rect: ContentRect, p: NormPoint) -> iced::Point {
    let (x, y) = rect.norm_to_screen(p);
    iced::Point::new(x, y)
}

fn stroke_width_px(style: StrokeStyle, rect: ContentRect) -> f32 {
    (f32::from(style.width_bp) / 10_000.0 * rect.w.max(rect.h)).max(1.0)
}

fn midpoint(a: iced::Point, b: iced::Point) -> iced::Point {
    iced::Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)
}

/// A smooth freehand path through `pts`: straight to the first midpoint,
/// then a quadratic Bezier per interior point (that point as control, the
/// segment ending at the next midpoint), straight to the last point. One
/// point is a dot (the caller fills a circle), two a straight segment.
fn smooth_stroke_path(pts: &[iced::Point]) -> canvas::Path {
    canvas::Path::new(|p| {
        if pts.is_empty() {
            return;
        }
        p.move_to(pts[0]);
        if pts.len() == 2 {
            p.line_to(pts[1]);
        } else {
            for i in 1..pts.len().saturating_sub(1) {
                p.quadratic_curve_to(pts[i], midpoint(pts[i], pts[i + 1]));
            }
            p.line_to(pts[pts.len() - 1]);
        }
    })
}

fn draw_freehand(
    frame: &mut canvas::Frame,
    rect: ContentRect,
    tool: ToolKind,
    style: StrokeStyle,
    points: &[NormPoint],
) {
    if points.is_empty() {
        return;
    }
    let width = stroke_width_px(style, rect);
    let mut color = color_from_rgba(style.color_rgba);
    if tool == ToolKind::Highlighter {
        // Alpha-blended pass: a swatch-opaque highlighter never paints
        // fully over what is under it (the wire style already carries the
        // translucency this client chose; this guards a peer's opaque one).
        color.a = color.a.min(0.45);
    }
    let pts: Vec<iced::Point> = points.iter().map(|p| norm_to_point(rect, *p)).collect();
    if pts.len() == 1 {
        let dot = canvas::Path::circle(pts[0], (width / 2.0).max(1.0));
        frame.fill(&dot, color);
        return;
    }
    let path = smooth_stroke_path(&pts);
    frame.stroke(
        &path,
        canvas::Stroke::default()
            .with_color(color)
            .with_width(width)
            .with_line_cap(canvas::LineCap::Round)
            .with_line_join(canvas::LineJoin::Round),
    );
}

fn draw_arrow(
    frame: &mut canvas::Frame,
    rect: ContentRect,
    style: StrokeStyle,
    start: NormPoint,
    end: NormPoint,
) {
    let a = norm_to_point(rect, start);
    let b = norm_to_point(rect, end);
    let width = stroke_width_px(style, rect);
    let color = color_from_rgba(style.color_rgba);
    let stroke = canvas::Stroke::default()
        .with_color(color)
        .with_width(width)
        .with_line_cap(canvas::LineCap::Round);
    let shaft = canvas::Path::new(|p| {
        p.move_to(a);
        p.line_to(b);
    });
    frame.stroke(&shaft, stroke);
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= f32::EPSILON {
        return;
    }
    let u = (dx / len, dy / len);
    let n = (-u.1, u.0);
    let wing = (len * 0.18).max(width * 1.5).min(len * 0.45);
    const COS30: f32 = 0.866_025_4;
    const SIN30: f32 = 0.5;
    let tip = |sign: f32| {
        iced::Point::new(
            b.x + wing * (-COS30 * u.0 + sign * SIN30 * n.0),
            b.y + wing * (-COS30 * u.1 + sign * SIN30 * n.1),
        )
    };
    for wing_tip in [tip(1.0), tip(-1.0)] {
        let wing_path = canvas::Path::new(|p| {
            p.move_to(b);
            p.line_to(wing_tip);
        });
        frame.stroke(&wing_path, stroke);
    }
}

fn draw_rect(
    frame: &mut canvas::Frame,
    rect: ContentRect,
    style: StrokeStyle,
    min: NormPoint,
    max: NormPoint,
) {
    let a = norm_to_point(rect, min);
    let b = norm_to_point(rect, max);
    let path = canvas::Path::rectangle(
        iced::Point::new(a.x.min(b.x), a.y.min(b.y)),
        iced::Size::new((b.x - a.x).abs(), (b.y - a.y).abs()),
    );
    frame.stroke(
        &path,
        canvas::Stroke::default()
            .with_color(color_from_rgba(style.color_rgba))
            .with_width(stroke_width_px(style, rect))
            .with_line_join(canvas::LineJoin::Round),
    );
}

fn draw_object(frame: &mut canvas::Frame, rect: ContentRect, object: &CanvasObjectData) {
    match object {
        CanvasObjectData::Freehand {
            tool,
            style,
            points,
        } => draw_freehand(frame, rect, *tool, *style, points),
        CanvasObjectData::Arrow { style, start, end } => {
            draw_arrow(frame, rect, *style, *start, *end)
        }
        CanvasObjectData::Rect { style, min, max } => draw_rect(frame, rect, *style, *min, *max),
        CanvasObjectData::Text {
            color_rgba,
            font_size_bp,
            pos,
            text,
        } => {
            let size = (rect.h * f32::from(*font_size_bp) / 10_000.0).max(10.0);
            frame.fill_text(canvas::Text {
                content: text.clone(),
                position: norm_to_point(rect, *pos),
                color: color_from_rgba(*color_rgba),
                size: iced::Pixels(size),
                ..canvas::Text::default()
            });
        }
    }
}

impl canvas::Program<Message> for WhiteboardProgram {
    type State = WbPointerState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: iced::Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let canvas::Event::Mouse(mouse_event) = event else {
            return None;
        };
        let position = cursor.position()?;
        let rect = ContentRect::whiteboard(bounds.width, bounds.height);
        let norm = rect.screen_to_norm(position.x - bounds.x, position.y - bounds.y)?;
        match mouse_event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                state.down = true;
                Some(
                    canvas::Action::publish(Message::Whiteboard(WbMsg::PointerPressed(norm)))
                        .and_capture(),
                )
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                state.down = false;
                Some(
                    canvas::Action::publish(Message::Whiteboard(WbMsg::PointerReleased(norm)))
                        .and_capture(),
                )
            }
            mouse::Event::CursorMoved { .. } => Some(
                canvas::Action::publish(Message::Whiteboard(WbMsg::PointerMoved(norm, state.down)))
                    .and_capture(),
            ),
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let objects = &self.objects;
        let committed = self.committed_cache.draw(renderer, bounds.size(), |frame| {
            let rect = ContentRect::whiteboard(bounds.width, bounds.height);
            // The white sheet the board is drawn on, fitted 16:9 into the
            // widget (letterboxed by the same rect pointer mapping uses).
            let sheet = canvas::Path::rectangle(
                iced::Point::new(rect.x, rect.y),
                iced::Size::new(rect.w, rect.h),
            );
            frame.fill(&sheet, iced::Color::WHITE);
            frame.stroke(
                &sheet,
                canvas::Stroke::default()
                    .with_color(iced::Color::from_rgba(0.75, 0.77, 0.8, 1.0))
                    .with_width(1.0),
            );
            for object in objects.iter() {
                draw_object(frame, rect, object);
            }
        });
        let live_strokes = &self.live_strokes;
        let lasers = &self.lasers;
        let shape_preview = &self.shape_preview;
        let now_ms = self.now_ms;
        let live = self.live_cache.draw(renderer, bounds.size(), |frame| {
            let rect = ContentRect::whiteboard(bounds.width, bounds.height);
            for stroke in live_strokes.iter() {
                draw_freehand(frame, rect, stroke.tool, stroke.style, &stroke.points);
                // A subtle author tag at the stroke's head: the last four hex
                // digits of the author's sender id, in muted ink.
                if let Some(head) = stroke.points.last() {
                    let at = norm_to_point(rect, *head);
                    frame.fill_text(canvas::Text {
                        content: format!("{:04x}", stroke.id.author & 0xFFFF),
                        position: iced::Point::new(at.x + 4.0, at.y - 4.0),
                        color: iced::Color::from_rgba(0.45, 0.47, 0.52, 0.8),
                        size: iced::Pixels(9.0),
                        ..canvas::Text::default()
                    });
                }
            }
            if let Some((tool, style, start, end)) = shape_preview {
                match tool {
                    ToolKind::Arrow => draw_arrow(frame, rect, *style, *start, *end),
                    ToolKind::Rect => draw_rect(frame, rect, *style, *start, *end),
                    _ => {}
                }
            }
            // Laser trails: a fading tail (each segment dimmer towards the
            // past) under a bright head dot, the whole trail fading with age.
            for trail in lasers.iter() {
                if trail.points.is_empty() {
                    continue;
                }
                let age = now_ms.saturating_sub(trail.updated_ms) as f32;
                let fade = (1.0 - age / LASER_TTL_MS as f32).clamp(0.0, 1.0);
                if fade <= 0.0 {
                    continue;
                }
                let pts: Vec<iced::Point> = trail
                    .points
                    .iter()
                    .map(|p| norm_to_point(rect, *p))
                    .collect();
                let n = pts.len();
                for (i, pair) in pts.windows(2).enumerate() {
                    let a = if n <= 1 {
                        0.0
                    } else {
                        i as f32 / (n - 1) as f32
                    };
                    let segment = canvas::Path::new(|p| {
                        p.move_to(pair[0]);
                        p.line_to(pair[1]);
                    });
                    frame.stroke(
                        &segment,
                        canvas::Stroke::default()
                            .with_color(iced::Color::from_rgba(
                                0.89,
                                0.1,
                                0.18,
                                0.7 * fade * (0.25 + 0.75 * a),
                            ))
                            .with_width(2.0)
                            .with_line_cap(canvas::LineCap::Round),
                    );
                }
                let head = pts[n - 1];
                let dot = canvas::Path::circle(head, 5.0);
                frame.fill(&dot, iced::Color::from_rgba(0.89, 0.1, 0.18, fade));
                let ring = canvas::Path::circle(head, 9.0);
                frame.stroke(
                    &ring,
                    canvas::Stroke::default()
                        .with_color(iced::Color::from_rgba(0.89, 0.1, 0.18, 0.6 * fade))
                        .with_width(1.5),
                );
            }
        });
        vec![committed, live]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        _bounds: iced::Rectangle,
        _cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        mouse::Interaction::Crosshair
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_proto::canvas::{encode_board_state_broadcast, encode_object_commit_broadcast};

    fn pt(x: f32, y: f32) -> NormPoint {
        NormPoint::from_f32(x, y)
    }

    #[test]
    fn content_rect_mapping_of_a_click() {
        // An 800x800 sheet letterboxes the 16:9 rect to y 175..625: the centre
        // click lands at the sheet centre, a click in the top letterbox is
        // refused (never clamped onto the sheet edge).
        let centre = screen_to_norm(800.0, 800.0, 400.0, 400.0).expect("centre inside");
        assert!((centre.to_f32().0 - 0.5).abs() < 0.001);
        assert!((centre.to_f32().1 - 0.5).abs() < 0.001);
        assert_eq!(screen_to_norm(800.0, 800.0, 400.0, 100.0), None);
        assert_eq!(screen_to_norm(800.0, 800.0, 400.0, 700.0), None);
        // An exact 16:9 viewport fills corner to corner.
        assert_eq!(
            screen_to_norm(1920.0, 1080.0, 0.0, 0.0),
            Some(NormPoint { x: 0, y: 0 })
        );
        assert_eq!(
            screen_to_norm(1920.0, 1080.0, 1920.0, 1080.0),
            Some(NormPoint {
                x: u16::MAX,
                y: u16::MAX
            })
        );
    }

    #[test]
    fn stroke_throttling_predicate_and_delta_flow() {
        assert!(!should_send_delta(1_000, 1_000));
        assert!(!should_send_delta(1_000, 1_019));
        assert!(should_send_delta(1_000, 1_020));
        assert!(should_send_delta(1_000, 5_000));
        // The flow behind the predicate: press sends the start delta at
        // once, a kept move inside the window is held, and the first move
        // at/after 20 ms flushes every held point in one delta.
        let mut wb = WbState {
            open: true,
            ..WbState::default()
        };
        wb.scene.set_local_author(4242);
        let start = pointer_pressed(&mut wb, pt(0.10, 0.50), 1_000);
        assert_eq!(start.len(), 1, "the start delta goes out on press");
        assert!(matches!(
            &start[0],
            CanvasMsg::StrokeDelta { is_start: true, .. }
        ));
        let held = pointer_moved(&mut wb, pt(0.20, 0.50), true, 1_010);
        assert!(held.is_empty(), "inside the 20 ms window nothing is sent");
        let flushed = pointer_moved(&mut wb, pt(0.30, 0.50), true, 1_020);
        assert_eq!(flushed.len(), 1, "at 20 ms the held points flush");
        match &flushed[0] {
            CanvasMsg::StrokeDelta {
                is_start, points, ..
            } => {
                assert!(!is_start);
                assert_eq!(points.len(), 2, "both held moves ride the flush");
            }
            other => panic!("expected a stroke delta, got {other:?}"),
        }
        let commit = pointer_released(&mut wb, pt(0.30, 0.50), 1_030);
        assert_eq!(commit.len(), 1, "pointer-up commits one object");
        assert!(matches!(&commit[0], CanvasMsg::ObjectCommit { .. }));
        assert!(
            wb.scene
                .object_on_page(
                    0,
                    ObjectId {
                        author: 4242,
                        local_seq: 1
                    }
                )
                .is_some(),
            "the commit is recorded locally at once"
        );
    }

    #[test]
    fn shortcut_suppression_while_text_editing() {
        // While the inline field is up, every canvas/reaction shortcut
        // stands down; with no field up, the keys work as usual.
        assert!(shortcuts_suppressed(true));
        assert!(!shortcuts_suppressed(false));
        // The app-facing form of the same rule, over the model field.
        let mut wb = WbState::default();
        assert!(!shortcuts_suppressed(wb.text_edit.is_some()));
        wb.text_edit = Some(WbTextEdit {
            pos: pt(0.25, 0.25),
            value: "xin ch\u{00e0}o".to_string(),
        });
        assert!(shortcuts_suppressed(wb.text_edit.is_some()));
    }

    #[test]
    fn snapshot_stream_parsing_and_application() {
        // Frame the SFU's stream by hand: a board-state frame, then one
        // commit-broadcast frame per object, each u16-LE length-prefixed.
        let mut stream = Vec::new();
        let frame = |stream: &mut Vec<u8>, bytes: &[u8]| {
            stream.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            stream.extend_from_slice(bytes);
        };
        frame(
            &mut stream,
            &encode_board_state_broadcast(true, 1, 2, 999, false, 41),
        );
        let data = CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: StrokeStyle {
                color_rgba: 0xFF00_00FF,
                width_bp: 100,
            },
            points: vec![pt(0.1, 0.1), pt(0.2, 0.2)],
        };
        frame(
            &mut stream,
            &encode_object_commit_broadcast(
                CanvasScope::Whiteboard { page: 1 },
                777,
                3,
                9,
                41,
                &data,
            ),
        );
        let parsed = parse_snapshot_stream(&stream).expect("stream parses");
        assert_eq!(parsed.len(), 2);
        assert!(matches!(parsed[0], CanvasMsg::BoardStateBroadcast { .. }));
        assert!(matches!(parsed[1], CanvasMsg::ObjectCommitBroadcast { .. }));
        // Applying it replaces the scene through the snapshot API and
        // mirrors the state frame's metadata.
        let mut wb = WbState::default();
        assert!(apply_snapshot_payload(&mut wb, &stream).expect("applies"));
        assert!(wb.open);
        assert_eq!(wb.active_page, 1);
        assert_eq!(wb.page_count, 2);
        assert_eq!(wb.owner_id, 999);
        assert!(!wb.allow_draw);
        assert_eq!(wb.revision, 41);
        assert!(
            wb.scene
                .object_on_page(
                    1,
                    ObjectId {
                        author: 777,
                        local_seq: 3
                    }
                )
                .is_some(),
            "the snapshot object landed on its scope page"
        );
        // A truncated stream and a stream with no state frame are refused.
        assert!(parse_snapshot_stream(&stream[..stream.len() - 1]).is_err());
        let mut no_state = Vec::new();
        frame(
            &mut no_state,
            &encode_object_commit_broadcast(CanvasScope::Whiteboard { page: 0 }, 1, 1, 1, 1, &data),
        );
        assert!(apply_snapshot_payload(&mut wb, &no_state).is_err());
    }

    #[test]
    fn export_filename_and_path_format() {
        assert_eq!(export_filename(0, 123), "whiteboard-page1-123.png");
        assert_eq!(export_filename(9, 456), "whiteboard-page10-456.png");
        let path = export_path_for(Path::new("C:\\Users\\me"), 2, 789);
        assert_eq!(
            path.file_name().expect("file name"),
            "whiteboard-page3-789.png"
        );
        assert_eq!(
            path.parent().expect("dir").file_name().expect("dir name"),
            "OpenRoom"
        );
        assert_eq!(
            path.parent()
                .expect("dir")
                .parent()
                .expect("downloads")
                .file_name()
                .expect("downloads name"),
            "Downloads"
        );
        assert!(path.starts_with("C:\\Users\\me"));
    }

    #[test]
    fn ticker_gating_predicate() {
        let mut wb = WbState::default();
        assert!(
            !wb_ticker_needed(&wb, 10_000),
            "an idle board needs no tick"
        );
        // A laser trail arms the ticker for its TTL (700 ms) and no longer.
        wb.scene.feed_laser(7, 1, pt(0.5, 0.5), 10_000);
        assert!(wb_ticker_needed(&wb, 10_000));
        assert!(wb_ticker_needed(&wb, 10_699));
        assert!(!wb_ticker_needed(&wb, 10_700), "age == TTL is expired");
        // A live stroke arms it for 5 s from its last delta.
        wb.scene.feed_live_stroke(
            8,
            1,
            ToolKind::Pen,
            StrokeStyle {
                color_rgba: 0xFF00_00FF,
                width_bp: 100,
            },
            &[pt(0.1, 0.1)],
            true,
            20_000,
        );
        assert!(wb_ticker_needed(&wb, 24_999));
        assert!(!wb_ticker_needed(&wb, 25_000));
        wb.scene.prune_ephemeral(25_000);
        assert!(!wb_ticker_needed(&wb, 25_000), "pruned is stopped");
    }

    #[test]
    fn revision_gap_and_resync_rate_limit() {
        assert!(!revision_gap(5, 5));
        assert!(!revision_gap(5, 6), "the next revision is no gap");
        assert!(revision_gap(5, 7), "skipping one is a gap");
        assert!(revision_gap(0, 2));
        assert!(resync_allowed(None, 1_000));
        assert!(!resync_allowed(Some(1_000), 2_999));
        assert!(resync_allowed(Some(1_000), 3_000));
        assert!(resync_allowed(Some(1_000), 1_000_000));
    }

    #[test]
    fn eraser_pressure_erases_the_topmost_hit() {
        let mut wb = WbState {
            open: true,
            tool: WbTool::Eraser,
            ..WbState::default()
        };
        let id = ObjectId {
            author: 55,
            local_seq: 4,
        };
        let data = CanvasObjectData::Rect {
            style: StrokeStyle {
                color_rgba: 0xFF00_00FF,
                width_bp: 100,
            },
            min: pt(0.2, 0.2),
            max: pt(0.4, 0.4),
        };
        assert!(wb.scene.apply_commit_broadcast_on_page(0, id, 1, 1, data));
        let out = pointer_pressed(&mut wb, pt(0.3, 0.2), 5_000);
        assert_eq!(out.len(), 1, "the top edge hit erases");
        assert!(matches!(
            &out[0],
            CanvasMsg::ObjectErase {
                target_author: 55,
                target_seq: 4,
                ..
            }
        ));
        assert!(wb.scene.object(id).is_none(), "removed locally at once");
        assert!(pointer_pressed(&mut wb, pt(0.9, 0.9), 5_100).is_empty());
    }

    #[test]
    fn pending_commits_stamp_on_first_tick_then_expire_at_the_ttl() {
        let mut wb = WbState::default();
        let id = ObjectId {
            author: 7,
            local_seq: 1,
        };
        wb.note_pending_commit(id);
        assert!(
            wb.expired_pending_commits(1_000).is_empty(),
            "the first tick stamps instead of expiring"
        );
        assert!(
            wb.expired_pending_commits(1_000 + PENDING_COMMIT_TTL_MS - 1)
                .is_empty()
        );
        assert_eq!(
            wb.expired_pending_commits(1_000 + PENDING_COMMIT_TTL_MS),
            vec![id]
        );
        assert!(wb.pending_commits.is_empty());
    }

    #[test]
    fn pending_commits_are_capped() {
        let mut wb = WbState::default();
        for seq in 0..(PENDING_COMMITS_MAX as u32 + 5) {
            wb.note_pending_commit(ObjectId {
                author: 1,
                local_seq: seq,
            });
        }
        assert_eq!(wb.pending_commits.len(), PENDING_COMMITS_MAX);
    }

    #[test]
    fn confirming_a_pending_commit_stops_its_expiry() {
        let mut wb = WbState::default();
        let id = ObjectId {
            author: 3,
            local_seq: 9,
        };
        wb.note_pending_commit(id);
        wb.confirm_pending_commit(id);
        assert!(
            wb.expired_pending_commits(PENDING_COMMIT_TTL_MS * 10)
                .is_empty()
        );
        assert!(wb.pending_commits.is_empty());
    }

    #[test]
    fn snapshot_deadline_expires_once_and_clears() {
        let mut wb = WbState {
            snapshot_started_ms: Some(1_000),
            ..WbState::default()
        };
        assert!(!wb.take_expired_snapshot(1_000 + SNAPSHOT_DEADLINE_MS - 1));
        assert!(wb.take_expired_snapshot(1_000 + SNAPSHOT_DEADLINE_MS));
        assert_eq!(wb.snapshot_started_ms, None);
        assert!(!wb.take_expired_snapshot(10_000));
    }

    #[test]
    fn ticker_needed_covers_pending_commits_and_snapshots() {
        let mut wb = WbState::default();
        assert!(!wb_ticker_needed(&wb, 0));
        wb.snapshot_started_ms = Some(0);
        assert!(wb_ticker_needed(&wb, 0));
        wb.snapshot_started_ms = None;
        wb.note_pending_commit(ObjectId {
            author: 1,
            local_seq: 1,
        });
        assert!(wb_ticker_needed(&wb, 0));
    }
}
