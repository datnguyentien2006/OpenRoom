//! The always-on pen: a floating, foldable dock plus a local ink layer drawn
//! over the meeting Stage.
//!
//! This is deliberately *not* the whiteboard or the screen-annotation layer.
//! Those are shared, wire-backed scenes (`crate::whiteboard`); the pen is a
//! local quick-ink surface that stays available in every meeting screen, with
//! one layer per surface (the Stage, each share session, each whiteboard page)
//! so strokes drawn over a share do not leak into the whiteboard and undo means
//! the same thing wherever the user is. Nothing here goes on the network.
//!
//! Coordinates are normalised to the drawing surface (`0.0..=1.0`), so a
//! stroke survives a window resize; widths are logical pixels and do not
//! scale, exactly like the prototype's pixel-width strokes.

use std::collections::BTreeMap;
use std::sync::Arc;

use iced::mouse;
use iced::widget::canvas;
use iced::{Color, Point, Rectangle, Size};

use openroom_client_core::canvas::ContentRect;

use crate::app::Message;
use crate::theme::{Tokens, color};

/// The dock's width, matching the prototype's 88 px floating dock.
pub const DOCK_W: f32 = 88.0;
/// The dock's height unfolded and folded, for clamping it inside the Stage.
pub const DOCK_UNFOLDED_H: f32 = 320.0;
pub const DOCK_FOLDED_H: f32 = 40.0;
/// The default position, the prototype's `left:14px; top:96px`.
pub const DOCK_HOME: Point = Point::new(14.0, 96.0);
/// How long a laser point stays visible, the prototype's 700 ms fade.
pub const LASER_TTL_MS: u64 = 700;
/// A laser trail is cut when the pointer pauses this long, so two separate
/// gestures do not draw a joining streak.
const LASER_GAP_MS: u64 = 120;
/// Minimum freehand point spacing in surface pixels, quoted at a 1000-pixel
/// reference surface: points are stored normalised 0..=1, and 2 px of a
/// 1000-px surface is the 0.002-normalised decimation step below. A drag
/// sample closer than this to the last kept point is dropped as decimation (the
/// release point still lands, see [`PenItem::extend_end`]).
const REFERENCE_SURFACE_PX: f32 = 1000.0;
const MIN_SEGMENT_STEP: f32 = 2.0;
/// Minimum spacing between two recorded freehand points, in normalised units.
const MIN_POINT_STEP: f32 = MIN_SEGMENT_STEP / REFERENCE_SURFACE_PX;
/// Most freehand points one stroke keeps; further drag samples are dropped so
/// a very long drag cannot grow the point buffer without bound.
const MAX_STROKE_POINTS: usize = 4096;
/// Most marks one layer keeps. A layer already at the cap evicts its oldest
/// mark(s) when a new one is committed, so ink cannot grow without bound over a
/// long meeting.
const MAX_PEN_ITEMS: usize = 2000;
/// Deepest undo history one layer keeps; older edits fall off the front. Redo
/// is bounded by the same depth.
const MAX_UNDO_DEPTH: usize = 50;
/// Eraser reach in normalised units.
pub const ERASER_RADIUS: f32 = 0.02;
/// The inline text tool's font size in logical pixels.
const TEXT_SIZE: f32 = 18.0;
/// Longest text the pen will add to a layer.
const MAX_TEXT_CHARS: usize = 500;

/// Which drawing surface a layer belongs to. One layer each: the plain Stage,
/// every share session, every whiteboard page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Surface {
    Stage,
    Share { session: u32 },
    Whiteboard { page: u8 },
}

/// The pen's seven tools, the prototype's set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PenTool {
    Pen,
    Highlighter,
    Arrow,
    Rect,
    Text,
    Laser,
    Eraser,
}

impl PenTool {
    pub const ALL: [PenTool; 7] = [
        PenTool::Pen,
        PenTool::Highlighter,
        PenTool::Arrow,
        PenTool::Rect,
        PenTool::Text,
        PenTool::Laser,
        PenTool::Eraser,
    ];

    /// A stable name for widget ids and tests.
    pub fn name(self) -> &'static str {
        match self {
            PenTool::Pen => "pen",
            PenTool::Highlighter => "highlighter",
            PenTool::Arrow => "arrow",
            PenTool::Rect => "rect",
            PenTool::Text => "text",
            PenTool::Laser => "laser",
            PenTool::Eraser => "eraser",
        }
    }

    fn is_freehand(self) -> bool {
        matches!(self, PenTool::Pen | PenTool::Highlighter)
    }

    fn is_shape(self) -> bool {
        matches!(self, PenTool::Arrow | PenTool::Rect)
    }
}

/// The three thickness presets, the prototype's `{2, 3.5, 6}` pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PenSize {
    S,
    M,
    L,
}

impl PenSize {
    pub const ALL: [PenSize; 3] = [PenSize::S, PenSize::M, PenSize::L];

    pub fn width_px(self) -> f32 {
        match self {
            PenSize::S => 2.0,
            PenSize::M => 3.5,
            PenSize::L => 6.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PenSize::S => "S",
            PenSize::M => "M",
            PenSize::L => "L",
        }
    }
}

/// The six swatches. `Ink` is the theme's text colour, so a stroke drawn on
/// the light metal is dark and one on the dark stage is light; the rest are
/// fixed hues from the prototype.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PenColor {
    Ink,
    Silver,
    Red,
    Blue,
    Green,
    Amber,
}

impl PenColor {
    pub const ALL: [PenColor; 6] = [
        PenColor::Ink,
        PenColor::Silver,
        PenColor::Red,
        PenColor::Blue,
        PenColor::Green,
        PenColor::Amber,
    ];

    pub fn resolve(self, t: Tokens) -> Color {
        match self {
            PenColor::Ink => color(t.text),
            PenColor::Silver => Color::from_rgb8(0x8e, 0x8e, 0x98),
            PenColor::Red => Color::from_rgb8(0xb3, 0x12, 0x1f),
            PenColor::Blue => Color::from_rgb8(0x25, 0x63, 0xeb),
            PenColor::Green => Color::from_rgb8(0x16, 0xa3, 0x4a),
            PenColor::Amber => Color::from_rgb8(0xea, 0x58, 0x0c),
        }
    }
}

/// One mark on a layer. Points are normalised to the drawing surface.
#[derive(Clone, Debug, PartialEq)]
pub enum PenItem {
    Freehand {
        tool: PenTool,
        color: PenColor,
        width_px: f32,
        points: Vec<Point>,
    },
    Shape {
        tool: PenTool,
        color: PenColor,
        width_px: f32,
        start: Point,
        end: Point,
    },
    Text {
        color: PenColor,
        at: Point,
        body: String,
    },
}

impl PenItem {
    fn start(tool: PenTool, color: PenColor, width_px: f32, at: Point) -> Self {
        if tool.is_shape() {
            PenItem::Shape {
                tool,
                color,
                width_px,
                start: at,
                end: at,
            }
        } else {
            PenItem::Freehand {
                tool,
                color,
                width_px,
                points: vec![at],
            }
        }
    }

    fn extend(&mut self, at: Point) {
        match self {
            PenItem::Freehand { points, .. } => {
                if points.len() < MAX_STROKE_POINTS
                    && points
                        .last()
                        .is_none_or(|last| distance(*last, at) >= MIN_POINT_STEP)
                {
                    points.push(at);
                }
            }
            PenItem::Shape { end, .. } => *end = at,
            PenItem::Text { .. } => {}
        }
    }

    /// Land the release point: always recorded for a freehand stroke (even
    /// closer than the decimation step, unless it is the point already kept),
    /// so the stroke ends where the pointer lifted.
    fn extend_end(&mut self, at: Point) {
        match self {
            PenItem::Freehand { points, .. } => {
                if points.last() != Some(&at) && points.len() < MAX_STROKE_POINTS {
                    points.push(at);
                }
            }
            PenItem::Shape { end, .. } => *end = at,
            PenItem::Text { .. } => {}
        }
    }

    /// A press with no drag is a dot for freehand and nothing for a shape.
    fn is_degenerate(&self) -> bool {
        match self {
            PenItem::Freehand { points, .. } => points.is_empty(),
            PenItem::Shape { start, end, .. } => distance(*start, *end) < MIN_POINT_STEP,
            PenItem::Text { body, .. } => body.trim().is_empty(),
        }
    }

    fn hits(&self, at: Point) -> bool {
        match self {
            PenItem::Freehand { points, .. } => match points.as_slice() {
                [] => false,
                [only] => distance(*only, at) <= ERASER_RADIUS,
                // The eraser reaches the drawn line, not just its vertices.
                _ => points
                    .windows(2)
                    .any(|pair| segment_distance(pair[0], pair[1], at) <= ERASER_RADIUS),
            },
            PenItem::Shape { start, end, .. } => {
                segment_distance(*start, *end, at) <= ERASER_RADIUS
            }
            PenItem::Text { at: anchor, .. } => distance(*anchor, at) <= ERASER_RADIUS * 2.0,
        }
    }
}

fn distance(a: Point, b: Point) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    (dx * dx + dy * dy).sqrt()
}

fn segment_distance(a: Point, b: Point, p: Point) -> f32 {
    let abx = b.x - a.x;
    let aby = b.y - a.y;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= f32::EPSILON {
        return distance(a, p);
    }
    let t = (((p.x - a.x) * abx + (p.y - a.y) * aby) / len_sq).clamp(0.0, 1.0);
    distance(Point::new(a.x + abx * t, a.y + aby * t), p)
}

/// One undoable layer edit. Undo inverts it; redo re-applies it. Each entry
/// carries enough data to be replayed in either direction.
///
/// Items are shared as `Arc<PenItem>`: committing, clearing, undoing and
/// redoing move references, never deep-copy point buffers.
#[derive(Clone, Debug)]
enum Edit {
    Added { index: usize, item: Arc<PenItem> },
    Removed { index: usize, item: Arc<PenItem> },
    Cleared { items: Vec<Arc<PenItem>> },
}

/// A laser trail: points with the clock reading when each was fed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaserTrail {
    pub points: Vec<(Point, u64)>,
}

/// One surface's marks, its undo/redo history and its laser trails.
#[derive(Clone, Debug, Default)]
pub struct PenLayer {
    pub items: Vec<Arc<PenItem>>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    pub lasers: Vec<LaserTrail>,
}

impl PenLayer {
    /// Push one undo entry, dropping the oldest past [`MAX_UNDO_DEPTH`].
    fn push_undo(&mut self, edit: Edit) {
        self.undo.push(edit);
        if self.undo.len() > MAX_UNDO_DEPTH {
            self.undo.remove(0);
        }
    }

    /// Push one redo entry, bounded like the undo stack.
    fn push_redo(&mut self, edit: Edit) {
        self.redo.push(edit);
        if self.redo.len() > MAX_UNDO_DEPTH {
            self.redo.remove(0);
        }
    }

    fn add(&mut self, item: PenItem) {
        if self.items.len() >= MAX_PEN_ITEMS {
            // Drop the oldest marks to make room. History that predates the
            // eviction cannot be replayed positionally against the shifted
            // list, so the layer's undo/redo reset with the eviction instead
            // of resurrecting or removing the wrong mark later.
            let excess = self.items.len() + 1 - MAX_PEN_ITEMS;
            self.items.drain(..excess);
            self.undo.clear();
            self.redo.clear();
            tracing::debug!(
                evicted = excess,
                cap = MAX_PEN_ITEMS,
                "pen layer item cap reached; dropped the oldest marks"
            );
        }
        let item = Arc::new(item);
        let index = self.items.len();
        self.items.push(Arc::clone(&item));
        self.push_undo(Edit::Added { index, item });
        self.redo.clear();
    }

    /// Remove the topmost item the eraser reaches.
    fn erase_at(&mut self, at: Point) -> Option<Arc<PenItem>> {
        let index = self.items.iter().rposition(|item| item.hits(at))?;
        let item = self.items.remove(index);
        self.push_undo(Edit::Removed {
            index,
            item: Arc::clone(&item),
        });
        self.redo.clear();
        Some(item)
    }

    fn clear(&mut self) {
        if self.items.is_empty() {
            return;
        }
        let items = std::mem::take(&mut self.items);
        self.push_undo(Edit::Cleared { items });
        self.redo.clear();
    }

    fn undo(&mut self) -> bool {
        let Some(edit) = self.undo.pop() else {
            return false;
        };
        let inverse = match edit {
            Edit::Added { index, item } => {
                if index < self.items.len() {
                    self.items.remove(index);
                }
                Edit::Added { index, item }
            }
            Edit::Removed { index, item } => {
                self.items
                    .insert(index.min(self.items.len()), Arc::clone(&item));
                Edit::Removed { index, item }
            }
            Edit::Cleared { items } => {
                let current = std::mem::replace(&mut self.items, items);
                Edit::Cleared { items: current }
            }
        };
        self.push_redo(inverse);
        true
    }

    fn redo(&mut self) -> bool {
        let Some(edit) = self.redo.pop() else {
            return false;
        };
        let inverse = match edit {
            Edit::Added { index, item } => {
                self.items
                    .insert(index.min(self.items.len()), Arc::clone(&item));
                Edit::Added { index, item }
            }
            Edit::Removed { index, item } => {
                if index < self.items.len() {
                    self.items.remove(index);
                }
                Edit::Removed { index, item }
            }
            Edit::Cleared { items: _ } => {
                // Re-applying a clear: keep what is there for the next undo.
                let current = std::mem::take(&mut self.items);
                Edit::Cleared { items: current }
            }
        };
        self.push_undo(inverse);
        true
    }

    fn feed_laser(&mut self, at: Point, now: u64) {
        let trail = match self.lasers.last_mut() {
            Some(trail)
                if trail
                    .points
                    .last()
                    .is_some_and(|(_, t)| now.saturating_sub(*t) <= LASER_GAP_MS)
                    && trail.points.len() < 64 =>
            {
                trail
            }
            _ => {
                self.lasers.push(LaserTrail::default());
                self.lasers.last_mut().expect("just pushed")
            }
        };
        trail.points.push((at, now));
        // A long drag keeps only its recent past.
        if self.lasers.len() > 8 {
            self.lasers.remove(0);
        }
    }

    fn expire_lasers(&mut self, now: u64) {
        for trail in &mut self.lasers {
            trail
                .points
                .retain(|(_, t)| now.saturating_sub(*t) < LASER_TTL_MS);
        }
        self.lasers.retain(|trail| !trail.points.is_empty());
    }

    fn lasers_alive(&self, now: u64) -> bool {
        self.lasers.iter().any(|trail| {
            trail
                .points
                .iter()
                .any(|(_, t)| now.saturating_sub(*t) < LASER_TTL_MS)
        })
    }
}

/// The inline text tool's field.
#[derive(Clone, Debug, PartialEq)]
pub struct PenTextEdit {
    pub at: Point,
    pub value: String,
}

/// A dock drag in progress: the pointer's window-space press point and the
/// dock position it started from. Position is `origin + (at - anchor)`, never
/// an accumulation of deltas, so dragging past an edge and back responds at
/// once. Window-space deltas equal Stage-space deltas (the Stage is offset,
/// never scaled), so no translation between the two is needed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragState {
    pub anchor: Point,
    pub origin: Point,
}

/// The whole pen: dock placement, selection, per-surface layers and the
/// in-flight stroke.
#[derive(Clone, Debug)]
pub struct PenState {
    pub tool: PenTool,
    pub size: PenSize,
    pub color: PenColor,
    pub folded: bool,
    /// Whether the ink layer is capturing pointer input. The dock is always
    /// visible; the canvas only arms on request, so an ordinary click on the
    /// Stage is never turned into a stroke.
    pub armed: bool,
    pub pos: Point,
    /// The effective Stage size (the area not reserved by an open drawer) the
    /// dock may occupy; recorded on every drag so overshoot clamps instead of
    /// accumulating and the persisted position is always valid.
    pub bounds: Option<Size>,
    pub surface: Surface,
    pub layers: BTreeMap<Surface, PenLayer>,
    pub stroke: Option<PenItem>,
    /// Whether a pointer press is currently down on the ink surface (covers
    /// eraser/laser drags that do not keep a `stroke`), so the fullscreen HUD
    /// holds awake while actively drawing.
    pub pointer_down: bool,
    /// The drag in progress, if any.
    pub drag: Option<DragState>,
    pub text_edit: Option<PenTextEdit>,
    /// Bumped whenever an in-flight pointer interaction is abandoned (surface
    /// change, disarm, focus loss). The canvas program compares this against
    /// its own copy so its `down` flag is cleared even though the button-up
    /// landed in another window and never arrived.
    pointer_epoch: u64,
}

impl Default for PenState {
    fn default() -> Self {
        Self {
            tool: PenTool::Pen,
            size: PenSize::M,
            color: PenColor::Ink,
            folded: false,
            // Off on entry: the dock's Pen control is the only way in, and
            // while disarmed the ink canvas is not mounted at all, so a click
            // on the Stage is never a stroke. The dock button and the P key
            // toggle it.
            armed: false,
            pos: DOCK_HOME,
            bounds: None,
            surface: Surface::Stage,
            layers: BTreeMap::new(),
            stroke: None,
            pointer_down: false,
            drag: None,
            text_edit: None,
            pointer_epoch: 0,
        }
    }
}

impl PenState {
    pub fn width_px(&self) -> f32 {
        self.size.width_px()
    }

    pub fn layer(&mut self) -> &mut PenLayer {
        self.layers.entry(self.surface).or_default()
    }

    pub fn layer_ref(&self) -> Option<&PenLayer> {
        self.layers.get(&self.surface)
    }

    /// Follow the meeting: the whiteboard page while the board is open, the
    /// share session while a share is live, the Stage otherwise. Changing
    /// surface abandons an unfinished stroke or text edit rather than
    /// committing it to the wrong layer.
    pub fn set_surface(&mut self, surface: Surface) {
        if self.surface == surface {
            return;
        }
        self.cancel_pointer();
        self.surface = surface;
    }

    /// Abandon an in-flight pointer interaction: window focus loss (the
    /// button-up lands in the other window), a surface change, or disarming.
    /// The unfinished stroke is discarded rather than committed, the inline
    /// text field is closed, and the epoch bump resets the canvas program's
    /// down flag so the next hover move is not published as a drag (which for
    /// eraser/laser would erase/lase without a button held).
    pub fn cancel_pointer(&mut self) {
        self.stroke = None;
        self.pointer_down = false;
        self.text_edit = None;
        self.pointer_epoch = self.pointer_epoch.wrapping_add(1);
    }

    pub fn dock_height(&self) -> f32 {
        if self.folded {
            DOCK_FOLDED_H
        } else {
            DOCK_UNFOLDED_H
        }
    }

    pub fn select_tool(&mut self, tool: PenTool) {
        self.tool = tool;
        self.armed = true;
        if tool != PenTool::Text {
            self.text_edit = None;
        }
        if !tool.is_freehand() && !tool.is_shape() {
            self.stroke = None;
        }
    }

    pub fn select_size(&mut self, size: PenSize) {
        self.size = size;
    }

    pub fn select_color(&mut self, color: PenColor) {
        self.color = color;
    }

    pub fn toggle_fold(&mut self) {
        self.folded = !self.folded;
        // Unfolding grows the dock downward; pull the stored position back
        // inside the bounds so the taller dock stays on the Stage.
        self.clamp_to_bounds();
    }

    /// The furthest top-left the dock may take in `bounds`: `[0, width -
    /// DOCK_W]` x `[0, height - dock_height()]`, never negative.
    fn clamp_pos(&self, pos: Point, bounds: Size) -> Point {
        Point::new(
            pos.x.clamp(0.0, (bounds.width - DOCK_W).max(0.0)),
            pos.y
                .clamp(0.0, (bounds.height - self.dock_height()).max(0.0)),
        )
    }

    /// Clamp the stored position to the last known Stage bounds, if any.
    fn clamp_to_bounds(&mut self) {
        if let Some(bounds) = self.bounds {
            self.pos = self.clamp_pos(self.pos, bounds);
        }
    }

    pub fn toggle_armed(&mut self) {
        self.armed = !self.armed;
        if !self.armed {
            self.cancel_pointer();
        }
    }

    pub fn press(&mut self, at: Point, now: u64) {
        self.pointer_down = true;
        match self.tool {
            PenTool::Eraser => {
                self.layer().erase_at(at);
            }
            PenTool::Text => {
                self.text_edit = Some(PenTextEdit {
                    at,
                    value: String::new(),
                });
            }
            PenTool::Laser => self.layer().feed_laser(at, now),
            tool => {
                self.stroke = Some(PenItem::start(tool, self.color, self.width_px(), at));
            }
        }
    }

    pub fn drag_point(&mut self, at: Point, now: u64) {
        // Only a held press moves the pointer: a queued move that lands after
        // focus loss/cancel must not erase or feed a laser with no button down.
        if !self.pointer_down {
            return;
        }
        match self.tool {
            PenTool::Eraser => {
                self.layer().erase_at(at);
            }
            PenTool::Laser => self.layer().feed_laser(at, now),
            _ => {
                if let Some(stroke) = &mut self.stroke {
                    stroke.extend(at);
                }
            }
        }
    }

    pub fn release(&mut self, at: Point) {
        self.pointer_down = false;
        if let Some(mut stroke) = self.stroke.take() {
            if self.tool.is_shape() {
                stroke.extend(at);
            } else if self.tool.is_freehand() {
                // Decimation drops close drag samples, but the stroke must end
                // where the pointer lifted: always land the release point.
                stroke.extend_end(at);
            }
            if !stroke.is_degenerate() {
                self.layer().add(stroke);
            }
        }
    }

    pub fn text_input(&mut self, value: String) {
        if let Some(edit) = &mut self.text_edit {
            edit.value = value;
        }
    }

    /// Commit the inline text. Empty or whitespace-only text is discarded.
    pub fn text_submit(&mut self) {
        let Some(edit) = self.text_edit.take() else {
            return;
        };
        let body: String = edit
            .value
            .trim()
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(MAX_TEXT_CHARS)
            .collect();
        if body.is_empty() {
            return;
        }
        let color = self.color;
        self.layer().add(PenItem::Text {
            color,
            at: edit.at,
            body,
        });
    }

    pub fn text_cancel(&mut self) {
        self.text_edit = None;
    }

    pub fn undo(&mut self) {
        self.stroke = None;
        self.layer().undo();
    }

    pub fn redo(&mut self) {
        self.stroke = None;
        self.layer().redo();
    }

    pub fn clear(&mut self) {
        self.stroke = None;
        self.layer().clear();
    }

    pub fn drag_start(&mut self, anchor: Point, bounds: Size) {
        self.bounds = Some(bounds);
        // A stored position from a larger window (or before the drawer opened)
        // is clamped before the drag anchors on it.
        self.clamp_to_bounds();
        self.drag = Some(DragState {
            anchor,
            origin: self.pos,
        });
    }

    /// Move the dock by the pointer's travel. `at` is the pointer in window
    /// space, the same space as the press anchor, so the travel is
    /// `at - anchor`: deltas are frame-independent and need no translation
    /// into the Stage's coordinates. The result is clamped to the Stage
    /// bounds recorded at drag start, and the raw travel stays absolute from
    /// the origin so overshoot past an edge never accumulates.
    pub fn drag_to(&mut self, at: Point) {
        let Some(drag) = self.drag else {
            return;
        };
        let raw = Point::new(
            drag.origin.x + at.x - drag.anchor.x,
            drag.origin.y + at.y - drag.anchor.y,
        );
        self.pos = match self.bounds {
            Some(bounds) => self.clamp_pos(raw, bounds),
            None => raw,
        };
    }

    pub fn drag_end(&mut self) {
        // Whatever happened during the drag, the persisted position must lie
        // inside the Stage the dock is drawn in.
        self.clamp_to_bounds();
        self.drag = None;
    }

    pub fn expire_lasers(&mut self, now: u64) {
        for layer in self.layers.values_mut() {
            layer.expire_lasers(now);
        }
    }

    pub fn ticker_needed(&self, now: u64) -> bool {
        self.layers.values().any(|layer| layer.lasers_alive(now))
    }
}

/// Every interaction the pen dock or its canvas can raise.
#[derive(Clone, Debug, PartialEq)]
pub enum PenMsg {
    Tool(PenTool),
    Size(PenSize),
    Color(PenColor),
    Undo,
    Redo,
    Clear,
    Fold,
    PointerPressed(Point),
    PointerMoved(Point),
    PointerReleased(Point),
    DragStart { anchor: Point, bounds: Size },
    DragTo(Point),
    DragEnd,
    TextInput(String),
    TextSubmit,
    TextCancel,
}

// -- the ink canvas ----------------------------------------------------------

/// The pen's pointer state, owned by the canvas widget between updates.
#[derive(Debug, Default)]
pub struct PenPointerState {
    down: bool,
    last: Option<Point>,
    /// The controller epoch this state belongs to; a mismatch means the
    /// interaction was cancelled and `down`/`last` are stale.
    epoch: u64,
}

/// A snapshot of what the ink canvas draws. Owning the marks (rather than
/// borrowing the model) keeps the program free of a lifetime and matches the
/// whiteboard program's shape.
pub struct PenProgram {
    /// The committed marks, shared with the layer as `Arc` (cloning the vec
    /// clones pointers, never point buffers).
    pub items: Vec<Arc<PenItem>>,
    pub stroke: Option<PenItem>,
    pub lasers: Vec<LaserTrail>,
    pub tokens: Tokens,
    pub now: u64,
    /// The picture's aspect on a shared screen: points are then normalised to
    /// the video content rectangle rather than the letterboxed element, so a
    /// stroke stays on the same pixel of the shared content through Fit, 1:1
    /// and every window resize. `None` means the whole surface is the canvas.
    pub content_aspect: Option<f32>,
    /// The controller's pointer epoch; when it changes the canvas state is
    /// reset before this event is handled.
    pub epoch: u64,
}

impl PenProgram {
    pub fn from_state(pen: &PenState, tokens: Tokens, now: u64) -> Self {
        let layer = pen.layer_ref();
        Self {
            items: layer.map(|layer| layer.items.clone()).unwrap_or_default(),
            stroke: pen.stroke.clone(),
            lasers: layer.map(|layer| layer.lasers.clone()).unwrap_or_default(),
            tokens,
            now,
            content_aspect: None,
            epoch: pen.pointer_epoch,
        }
    }

    pub fn with_content_aspect(mut self, aspect: Option<f32>) -> Self {
        self.content_aspect = aspect;
        self
    }

    /// The drawing rectangle for these bounds: the video content rect when an
    /// aspect is known, the whole surface otherwise.
    fn content_rect(&self, bounds: Rectangle) -> ContentRect {
        match self.content_aspect {
            Some(aspect) => ContentRect::fit_contain(bounds.width, bounds.height, aspect),
            None => ContentRect::fit_contain(
                bounds.width,
                bounds.height,
                bounds.width.max(1.0) / bounds.height.max(1.0),
            ),
        }
    }
}

impl canvas::Program<Message> for PenProgram {
    type State = PenPointerState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        // A cancelled interaction (focus loss, surface change, disarm) never
        // got its ButtonReleased: clear the stale down state before handling
        // this event so a later hover move cannot draw/erase/lase.
        if state.epoch != self.epoch {
            state.epoch = self.epoch;
            state.down = false;
            state.last = None;
        }
        let canvas::Event::Mouse(mouse_event) = event else {
            return None;
        };

        // The canvas widget forwards every window event to its program, so
        // the program is the one that must reject points outside its bounds.
        // `position_in` is widget-local: no manual bounds subtraction. On a
        // shared screen the point is then mapped into the video content rect,
        // so the normalised coordinate names a point of the picture itself.
        let rect = self.content_rect(bounds);
        let norm = |position: Point| {
            rect.screen_to_norm(position.x, position.y)
                .map(|p| Point::new(f32::from(p.x) / 65535.0, f32::from(p.y) / 65535.0))
        };

        let action: Option<canvas::Action<Message>> = if matches!(
            mouse_event,
            mouse::Event::ButtonReleased(mouse::Button::Left)
        ) {
            let was_down = state.down;
            state.down = false;
            let at = state.last.take();
            if !was_down {
                None
            } else {
                at.map(|at| {
                    canvas::Action::publish(Message::Pen(PenMsg::PointerReleased(at))).and_capture()
                })
            }
        } else if let Some(position) = cursor.position_in(bounds).and_then(norm) {
            let at = position;
            match mouse_event {
                mouse::Event::ButtonPressed(mouse::Button::Left) => {
                    state.down = true;
                    state.last = Some(at);
                    Some(
                        canvas::Action::publish(Message::Pen(PenMsg::PointerPressed(at)))
                            .and_capture(),
                    )
                }
                mouse::Event::CursorMoved { .. } => {
                    state.last = Some(at);
                    if state.down {
                        Some(
                            canvas::Action::publish(Message::Pen(PenMsg::PointerMoved(at)))
                                .and_capture(),
                        )
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };

        action
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let rect = self.content_rect(bounds);
        for item in &self.items {
            draw_item(&mut frame, item.as_ref(), rect, self.tokens);
        }
        draw_lasers(&mut frame, &self.lasers, rect, self.now);
        if let Some(stroke) = &self.stroke {
            draw_item(&mut frame, stroke, rect, self.tokens);
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if cursor.is_over(bounds) {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::default()
        }
    }
}

fn map(point: Point, rect: ContentRect) -> Point {
    Point::new(rect.x + point.x * rect.w, rect.y + point.y * rect.h)
}

fn draw_item(frame: &mut canvas::Frame, item: &PenItem, rect: ContentRect, t: Tokens) {
    match item {
        PenItem::Freehand {
            tool,
            color: pen_color,
            width_px,
            points,
        } => {
            let (width, alpha) = if *tool == PenTool::Highlighter {
                (width_px * 4.0, 0.32)
            } else {
                (*width_px, 1.0)
            };
            let ink = pen_color.resolve(t).scale_alpha(alpha);
            // Map on the fly into the path builder instead of collecting a
            // mapped point vector on every draw; geometry is identical.
            let Some(first) = points.first().map(|p| map(*p, rect)) else {
                return;
            };
            if points.len() == 1 {
                frame.fill(&canvas::Path::circle(first, width / 2.0), ink);
                return;
            }
            let path = canvas::Path::new(|p| {
                p.move_to(first);
                for point in points.iter().skip(1) {
                    p.line_to(map(*point, rect));
                }
            });
            frame.stroke(
                &path,
                canvas::Stroke::default()
                    .with_color(ink)
                    .with_width(width)
                    .with_line_cap(canvas::LineCap::Round)
                    .with_line_join(canvas::LineJoin::Round),
            );
        }
        PenItem::Shape {
            tool,
            color: pen_color,
            width_px,
            start,
            end,
        } => {
            let ink = pen_color.resolve(t);
            let start = map(*start, rect);
            let end = map(*end, rect);
            let stroke = canvas::Stroke::default()
                .with_color(ink)
                .with_width(*width_px)
                .with_line_cap(canvas::LineCap::Round)
                .with_line_join(canvas::LineJoin::Round);
            if *tool == PenTool::Arrow {
                let shaft = canvas::Path::new(|p| {
                    p.move_to(start);
                    p.line_to(end);
                });
                frame.stroke(&shaft, stroke);
                let dx = end.x - start.x;
                let dy = end.y - start.y;
                let len = (dx * dx + dy * dy).sqrt();
                if len > 0.5 {
                    let (ux, uy) = (dx / len, dy / len);
                    let wing = (len * 0.18).max(width_px * 1.5).min(len * 0.45);
                    let back = Point::new(end.x - ux * wing, end.y - uy * wing);
                    let normal = Point::new(-uy, ux);
                    let head = canvas::Path::new(|p| {
                        p.move_to(Point::new(
                            back.x + normal.x * wing * 0.5,
                            back.y + normal.y * wing * 0.5,
                        ));
                        p.line_to(end);
                        p.line_to(Point::new(
                            back.x - normal.x * wing * 0.5,
                            back.y - normal.y * wing * 0.5,
                        ));
                    });
                    frame.stroke(&head, stroke);
                }
            } else {
                let path = canvas::Path::new(|p| {
                    p.move_to(start);
                    p.line_to(Point::new(end.x, start.y));
                    p.line_to(end);
                    p.line_to(Point::new(start.x, end.y));
                    p.close();
                });
                frame.stroke(&path, stroke);
            }
        }
        PenItem::Text {
            color: pen_color,
            at,
            body,
        } => {
            frame.fill_text(canvas::Text {
                content: body.clone(),
                position: map(*at, rect),
                color: pen_color.resolve(t),
                size: iced::Pixels(TEXT_SIZE),
                ..canvas::Text::default()
            });
        }
    }
}

fn draw_lasers(frame: &mut canvas::Frame, trails: &[LaserTrail], rect: ContentRect, now: u64) {
    for trail in trails {
        for pair in trail.points.windows(2) {
            let [(a, ta), (b, tb)] = pair else {
                continue;
            };
            let age = now.saturating_sub((*ta).max(*tb));
            if age >= LASER_TTL_MS {
                continue;
            }
            let fade = 1.0 - age as f32 / LASER_TTL_MS as f32;
            let ink = Color::from_rgb8(0xdc, 0x26, 0x26).scale_alpha(fade);
            let path = canvas::Path::new(|p| {
                p.move_to(map(*a, rect));
                p.line_to(map(*b, rect));
            });
            frame.stroke(
                &path,
                canvas::Stroke::default()
                    .with_color(ink)
                    .with_width(3.0)
                    .with_line_cap(canvas::LineCap::Round)
                    .with_line_join(canvas::LineJoin::Round),
            );
        }
        // The head, while it is fresh.
        if let Some((head, t)) = trail.points.last() {
            let age = now.saturating_sub(*t);
            if age < LASER_TTL_MS {
                let fade = 1.0 - age as f32 / LASER_TTL_MS as f32;
                let center = map(*head, rect);
                frame.fill(
                    &canvas::Path::circle(center, 4.0),
                    Color::from_rgb8(0xdc, 0x26, 0x26).scale_alpha(fade),
                );
            }
        }
    }
}

// -- the drag grip -----------------------------------------------------------

/// The grip's pointer state.
#[derive(Debug, Default)]
pub struct GripState {
    down: bool,
}

/// The dock's grab handle: a dotted pad that publishes the pointer's
/// window-space drag points. It is a canvas rather than a button because a
/// drag is a stream of positions, not one press. The dots turn red while the
/// ink layer is armed, so the dock says whether a drag on the Stage would
/// draw.
pub struct GripProgram {
    pub armed: bool,
    /// The effective Stage size the dock is drawn in, carried with the press
    /// so the drag model clamps against exactly the space on screen.
    pub bounds: Size,
}

impl canvas::Program<Message> for GripProgram {
    type State = GripState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let canvas::Event::Mouse(mouse_event) = event else {
            return None;
        };
        match mouse_event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                // Confirm the press is on the grip, then anchor in window
                // space: the grip moves with the dock, so its local origin is
                // no fixed reference for the travel.
                let _ = cursor.position_in(bounds)?;
                state.down = true;
                let at = cursor.position().unwrap_or_default();
                Some(
                    canvas::Action::publish(Message::Pen(PenMsg::DragStart {
                        anchor: at,
                        bounds: self.bounds,
                    }))
                    .and_capture(),
                )
            }
            mouse::Event::CursorMoved { .. } if state.down => {
                // Window space, like the anchor, so the travel is 1:1.
                let at = cursor.position().unwrap_or_default();
                Some(canvas::Action::publish(Message::Pen(PenMsg::DragTo(at))).and_capture())
            }
            // A release only belongs to the grip if the press did: capturing
            // every release would swallow ordinary clicks on the Stage below.
            mouse::Event::ButtonReleased(mouse::Button::Left) if state.down => {
                state.down = false;
                Some(canvas::Action::publish(Message::Pen(PenMsg::DragEnd)).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let dot = 1.5;
        let gap = 6.0;
        let cols = 3;
        let rows = 2;
        let total_w = cols as f32 * gap;
        let total_h = rows as f32 * gap;
        let ox = (bounds.width - total_w) / 2.0;
        let oy = (bounds.height - total_h) / 2.0;
        let ink = if self.armed {
            Color::from_rgb8(0xdc, 0x26, 0x26)
        } else {
            Color::from_rgba(0.5, 0.5, 0.55, 0.8)
        };
        for row in 0..rows {
            for col in 0..cols {
                let center = Point::new(ox + col as f32 * gap, oy + row as f32 * gap);
                frame.fill(&canvas::Path::circle(center, dot), ink);
            }
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if cursor.is_over(bounds) {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    fn draw_stroke(pen: &mut PenState, points: &[(f32, f32)]) {
        let first = at(points[0].0, points[0].1);
        pen.press(first, 0);
        for (x, y) in &points[1..] {
            pen.drag_point(at(*x, *y), 0);
        }
        let last = at(points[points.len() - 1].0, points[points.len() - 1].1);
        pen.release(last);
    }

    #[test]
    fn a_stroke_lands_on_its_surface_and_not_another() {
        let mut pen = PenState::default();
        draw_stroke(&mut pen, &[(0.1, 0.1), (0.2, 0.2), (0.3, 0.25)]);
        pen.set_surface(Surface::Share { session: 7 });
        draw_stroke(&mut pen, &[(0.5, 0.5), (0.6, 0.6)]);

        let stage = pen.layers.get(&Surface::Stage).expect("stage layer");
        assert_eq!(stage.items.len(), 1);
        let share = pen
            .layers
            .get(&Surface::Share { session: 7 })
            .expect("share layer");
        assert_eq!(share.items.len(), 1);
        // The share stroke did not leak into the Stage layer.
        assert_ne!(stage.items[0], share.items[0]);
    }

    #[test]
    fn changing_surface_abandons_an_unfinished_stroke() {
        let mut pen = PenState::default();
        pen.press(at(0.1, 0.1), 0);
        pen.drag_point(at(0.2, 0.2), 0);
        pen.set_surface(Surface::Whiteboard { page: 2 });
        assert!(pen.stroke.is_none());
        pen.release(at(0.3, 0.3));
        assert!(
            pen.layers
                .get(&Surface::Stage)
                .is_none_or(|l| l.items.is_empty())
        );
    }

    #[test]
    fn undo_and_redo_walk_the_layer_history() {
        let mut pen = PenState::default();
        draw_stroke(&mut pen, &[(0.1, 0.1), (0.2, 0.2)]);
        draw_stroke(&mut pen, &[(0.4, 0.4), (0.5, 0.5)]);
        assert_eq!(pen.layer_ref().unwrap().items.len(), 2);
        pen.undo();
        assert_eq!(pen.layer_ref().unwrap().items.len(), 1);
        pen.redo();
        assert_eq!(pen.layer_ref().unwrap().items.len(), 2);
    }

    #[test]
    fn undoing_an_erase_puts_the_item_back() {
        let mut pen = PenState::default();
        draw_stroke(&mut pen, &[(0.2, 0.2), (0.25, 0.25)]);
        pen.tool = PenTool::Eraser;
        pen.press(at(0.22, 0.22), 0);
        assert!(pen.layer_ref().unwrap().items.is_empty());
        pen.undo();
        assert_eq!(pen.layer_ref().unwrap().items.len(), 1);
    }

    #[test]
    fn a_shape_with_no_drag_commits_nothing() {
        let mut pen = PenState::default();
        pen.select_tool(PenTool::Rect);
        pen.press(at(0.3, 0.3), 0);
        pen.release(at(0.3, 0.3));
        assert!(pen.layer_ref().is_none_or(|l| l.items.is_empty()));
    }

    #[test]
    fn the_highlighter_is_wider_and_fainter_at_draw_time_only() {
        // The stored width is the selected preset; the ×4 and the alpha are a
        // rendering decision, so two tools at the same size store the same
        // width and differ only by tool.
        let mut pen = PenState {
            size: PenSize::S,
            tool: PenTool::Highlighter,
            ..PenState::default()
        };
        draw_stroke(&mut pen, &[(0.1, 0.1), (0.2, 0.2)]);
        let PenItem::Freehand { width_px, tool, .. } = pen.layer_ref().unwrap().items[0].as_ref()
        else {
            panic!("a freehand item");
        };
        assert_eq!(*width_px, PenSize::S.width_px());
        assert_eq!(*tool, PenTool::Highlighter);
    }

    #[test]
    fn text_commits_trimmed_and_control_characters_are_dropped() {
        let mut pen = PenState::default();
        pen.select_tool(PenTool::Text);
        pen.press(at(0.4, 0.4), 0);
        pen.text_input("  hello\u{7} world  ".into());
        pen.text_submit();
        let PenItem::Text { body, .. } = pen.layer_ref().unwrap().items[0].as_ref() else {
            panic!("a text item");
        };
        assert_eq!(body, "hello world");
    }

    #[test]
    fn empty_text_is_not_committed() {
        let mut pen = PenState::default();
        pen.select_tool(PenTool::Text);
        pen.press(at(0.4, 0.4), 0);
        pen.text_input("   ".into());
        pen.text_submit();
        assert!(pen.layer_ref().is_none_or(|l| l.items.is_empty()));
        assert!(pen.text_edit.is_none());
    }

    #[test]
    fn laser_points_fade_at_the_ttl_and_drive_the_ticker() {
        let mut pen = PenState {
            tool: PenTool::Laser,
            ..PenState::default()
        };
        pen.press(at(0.2, 0.2), 1_000);
        pen.drag_point(at(0.3, 0.3), 1_100);
        assert!(pen.ticker_needed(1_100));
        pen.expire_lasers(1_100 + LASER_TTL_MS);
        assert!(!pen.ticker_needed(1_100 + LASER_TTL_MS));
        assert!(pen.layer_ref().unwrap().lasers.is_empty());
    }

    #[test]
    fn a_pause_cuts_the_laser_trail() {
        let mut pen = PenState {
            tool: PenTool::Laser,
            ..PenState::default()
        };
        pen.press(at(0.2, 0.2), 0);
        pen.drag_point(at(0.3, 0.3), 1_000);
        let layer = pen.layer_ref().unwrap();
        assert_eq!(layer.lasers.len(), 2);
    }

    #[test]
    fn dragging_is_absolute_from_the_press_so_overshoot_retraces_at_once() {
        let mut pen = PenState {
            pos: at(100.0, 100.0),
            ..PenState::default()
        };
        pen.drag_start(at(10.0, 10.0), Size::new(2000.0, 2000.0));
        pen.drag_to(at(15.0, 13.0));
        assert_eq!(pen.pos, at(105.0, 103.0));
        // Well past any edge: the raw travel is origin plus the pointer
        // travel (clamped for the stored position), so coming back moves the
        // dock immediately without accumulated overshoot.
        pen.drag_to(at(10_000.0, 10_000.0));
        assert_eq!(pen.pos, at(2000.0 - DOCK_W, 2000.0 - DOCK_UNFOLDED_H));
        pen.drag_to(at(10.0, 10.0));
        assert_eq!(pen.pos, at(100.0, 100.0));
        pen.drag_end();
        pen.drag_to(at(50.0, 50.0));
        assert_eq!(pen.pos, at(100.0, 100.0));
    }

    #[test]
    fn a_window_space_press_moves_the_dock_one_to_one() {
        let mut pen = PenState {
            pos: at(10.0, 10.0),
            ..PenState::default()
        };
        // The press carries the pointer's window position, not a grip-local
        // one: a 420 x 310 pointer jump moves the dock exactly that far.
        pen.drag_start(at(100.0, 100.0), Size::new(2000.0, 1000.0));
        pen.drag_to(at(520.0, 410.0));
        assert_eq!(pen.pos, at(430.0, 320.0));
        pen.drag_end();
        assert!(pen.drag.is_none());
    }

    #[test]
    fn dragging_clamps_to_the_stage_bounds_and_never_accumulates_overshoot() {
        let bounds = Size::new(400.0, 500.0);
        let mut pen = PenState {
            pos: at(40.0, 40.0),
            ..PenState::default()
        };
        pen.drag_start(at(100.0, 100.0), bounds);
        // Overshoot right and bottom clamps to width - DOCK_W and height -
        // dock_height (the dock is 320 px tall unfolded).
        pen.drag_to(at(10_000.0, 10_000.0));
        assert_eq!(pen.pos, at(400.0 - DOCK_W, 500.0 - DOCK_UNFOLDED_H));
        // Overshoot left and top clamps at the origin corner.
        pen.drag_to(at(-10_000.0, -10_000.0));
        assert_eq!(pen.pos, at(0.0, 0.0));
        // Retracing is still absolute from the press, so coming back inside
        // lands exactly where the pointer says rather than at a stale edge.
        pen.drag_to(at(200.0, 160.0)); // travel +100,+60 from (40,40)
        assert_eq!(pen.pos, at(140.0, 100.0));
        pen.drag_end();
        assert!(pen.drag.is_none());
        assert_eq!(pen.bounds, Some(bounds));
        // A persisted position from a larger window is clamped on the next
        // drag start and again on drag end.
        pen.pos = at(9999.0, 9999.0);
        pen.drag_start(at(0.0, 0.0), Size::new(500.0, 500.0));
        assert_eq!(pen.pos, at(500.0 - DOCK_W, 500.0 - DOCK_UNFOLDED_H));
        pen.pos = at(-50.0, 9999.0);
        pen.drag_end();
        assert_eq!(pen.pos, at(0.0, 500.0 - DOCK_UNFOLDED_H));
    }

    #[test]
    fn folding_clamps_the_dock_to_the_bounds() {
        let bounds = Size::new(400.0, 350.0);
        let mut pen = PenState {
            pos: at(0.0, 30.0), // exactly the unfolded limit in 350 px
            ..PenState::default()
        };
        pen.drag_start(at(0.0, 0.0), bounds);
        pen.drag_end();
        assert_eq!(pen.pos.y, 350.0 - DOCK_UNFOLDED_H);
        // Folded, the dock is shorter: the same y is valid, and the folded
        // limit is 310 px (height - DOCK_FOLDED_H = 40).
        pen.toggle_fold();
        assert_eq!(pen.pos.y, 30.0);
        pen.drag_start(at(0.0, 0.0), bounds);
        pen.drag_to(at(0.0, 10_000.0));
        assert_eq!(pen.pos.y, 350.0 - DOCK_FOLDED_H);
        pen.drag_end();
        // Unfolding pulls the stored top back up so the taller dock fits.
        pen.toggle_fold();
        assert_eq!(pen.pos.y, 350.0 - DOCK_UNFOLDED_H);
    }

    #[test]
    fn the_pen_opens_disarmed_and_only_an_explicit_toggle_arms_it() {
        let mut pen = PenState::default();
        assert!(!pen.armed, "joining a room must not arm the pen");
        pen.toggle_armed();
        assert!(pen.armed);
        pen.toggle_armed();
        assert!(!pen.armed);
        // Choosing a tool while the dock is up keeps it armed; the toggle is
        // the gate, not the selection.
        pen.toggle_armed();
        pen.select_tool(PenTool::Highlighter);
        assert!(pen.armed);
    }

    #[test]
    fn clear_is_one_undoable_step() {
        let mut pen = PenState::default();
        draw_stroke(&mut pen, &[(0.1, 0.1), (0.2, 0.2)]);
        draw_stroke(&mut pen, &[(0.3, 0.3), (0.4, 0.4)]);
        pen.clear();
        assert!(pen.layer_ref().unwrap().items.is_empty());
        pen.undo();
        assert_eq!(pen.layer_ref().unwrap().items.len(), 2);
    }

    #[test]
    fn freehand_decimation_drops_close_points_but_keeps_the_release_point() {
        let mut pen = PenState::default();
        pen.press(at(0.100, 0.100), 0);
        // Closer than the 0.002-normalised (2 px on a 1000 px surface) step:
        // dropped by decimation.
        pen.drag_point(at(0.101, 0.100), 0);
        // At the step: kept.
        pen.drag_point(at(0.103, 0.100), 0);
        // The release point is closer than the step to the last kept point,
        // but a stroke must end where the pointer lifted: kept regardless.
        pen.release(at(0.104, 0.100));
        let layer = pen.layer_ref().expect("layer");
        let PenItem::Freehand { points, .. } = layer.items[0].as_ref() else {
            panic!("a freehand item");
        };
        assert_eq!(points.len(), 3, "points: {points:?}");
        assert_eq!(points[0], at(0.100, 0.100));
        assert_eq!(points[1], at(0.103, 0.100));
        assert_eq!(points[2], at(0.104, 0.100), "the release point must land");
    }

    #[test]
    fn a_layer_at_the_item_cap_evicts_the_oldest_mark() {
        let mut layer = PenLayer::default();
        for i in 0..(MAX_PEN_ITEMS + 5) {
            layer.add(PenItem::Text {
                color: PenColor::Ink,
                at: at(0.5, 0.5),
                body: i.to_string(),
            });
        }
        assert_eq!(
            layer.items.len(),
            MAX_PEN_ITEMS,
            "the item cap did not hold"
        );
        let PenItem::Text { body, .. } = layer.items[0].as_ref() else {
            panic!("a text item");
        };
        assert_eq!(*body, "5", "the oldest marks were not the ones evicted");
        let PenItem::Text { body, .. } = layer.items[MAX_PEN_ITEMS - 1].as_ref() else {
            panic!("a text item");
        };
        assert_eq!(*body, (MAX_PEN_ITEMS + 4).to_string());
        // The eviction cleared the pre-eviction history, so the only undo left
        // is the add of the newest mark itself: it removes that mark (never a
        // shifted older one), and a second undo has nothing to replay.
        assert!(layer.undo(), "the newest mark's own undo must survive");
        assert_eq!(layer.items.len(), MAX_PEN_ITEMS - 1);
        let PenItem::Text { body, .. } = layer.items[0].as_ref() else {
            panic!("a text item");
        };
        assert_eq!(*body, "5", "undo removed the wrong mark after eviction");
        assert!(!layer.undo(), "undo ran against evicted history");
    }

    #[test]
    fn undo_depth_is_capped_and_drops_the_oldest_edits() {
        let mut pen = PenState::default();
        for i in 0..(MAX_UNDO_DEPTH + 10) {
            let x = 0.05 + i as f32 * 0.01;
            draw_stroke(&mut pen, &[(x, 0.1), (x + 0.005, 0.1)]);
        }
        {
            let layer = pen.layer_ref().expect("layer");
            assert_eq!(layer.items.len(), MAX_UNDO_DEPTH + 10);
            assert_eq!(
                layer.undo.len(),
                MAX_UNDO_DEPTH,
                "the undo stack was not capped"
            );
        }
        for _ in 0..MAX_UNDO_DEPTH {
            pen.undo();
        }
        let layer = pen.layer_ref().expect("layer");
        assert!(
            layer.undo.is_empty(),
            "more than MAX_UNDO_DEPTH edits were undone"
        );
        assert_eq!(
            layer.items.len(),
            10,
            "the oldest strokes must survive once the undo cap dropped their edits"
        );
        assert!(!pen.layer().undo(), "an empty undo stack reported an undo");
    }

    #[test]
    fn pen_items_are_shared_as_arcs_across_undo_redo_and_the_program() {
        let mut pen = PenState::default();
        draw_stroke(&mut pen, &[(0.1, 0.1), (0.2, 0.2), (0.3, 0.3)]);
        let layer = pen.layer_ref().expect("layer");
        let committed = Arc::clone(&layer.items[0]);
        // One reference in the layer and one in the undo entry; the clone the
        // test holds is the third. A deep copy on commit would show two.
        assert_eq!(
            Arc::strong_count(&committed),
            3,
            "commit deep-copied the item instead of sharing it"
        );

        pen.undo();
        assert!(pen.layer_ref().expect("layer").items.is_empty());
        assert_eq!(
            Arc::strong_count(&committed),
            2,
            "undo deep-copied the item instead of moving its Arc"
        );
        pen.redo();
        let restored = Arc::clone(&pen.layer_ref().expect("layer").items[0]);
        assert!(
            Arc::ptr_eq(&committed, &restored),
            "redo restored a different item value"
        );
        drop(restored);
        // items + undo entry + the test's clone.
        assert_eq!(Arc::strong_count(&committed), 3);

        let program = PenProgram::from_state(&pen, crate::theme::tokens(false), 0);
        assert!(
            Arc::ptr_eq(&program.items[0], &committed),
            "the canvas program deep-copied the layer's items"
        );
        assert_eq!(program.items.len(), 1);
        // items + undo entry + the test's clone + the program's vec.
        assert_eq!(Arc::strong_count(&committed), 4);
    }

    #[test]
    fn cancel_pointer_discards_the_stroke_and_resets_the_canvas_down_state() {
        use iced::widget::canvas::Program;

        let tokens = crate::theme::tokens(false);
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let mut pen = PenState {
            armed: true,
            ..PenState::default()
        };

        let program = PenProgram::from_state(&pen, tokens, 0);
        let mut state = PenPointerState::default();
        let press = canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let press_here = mouse::Cursor::Available(Point::new(10.0, 10.0));
        assert!(
            program
                .update(&mut state, &press, bounds, press_here)
                .is_some(),
            "a press on the canvas did not publish anything"
        );

        pen.press(at(0.1, 0.1), 0);
        pen.drag_point(at(0.2, 0.2), 0);
        assert!(pen.stroke.is_some() && pen.pointer_down);
        pen.cancel_pointer();
        assert!(pen.stroke.is_none(), "a cancelled stroke survived");
        assert!(!pen.pointer_down, "a cancelled pointer stayed down");
        assert!(
            pen.layers
                .get(&Surface::Stage)
                .is_none_or(|layer| layer.items.is_empty()),
            "a cancelled stroke was committed"
        );

        // The new program carries the bumped epoch: the first hover after a
        // refocus must not be published as a drag, and a fresh press works.
        let program = PenProgram::from_state(&pen, tokens, 0);
        let hover = canvas::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(20.0, 20.0),
        });
        let hover_here = mouse::Cursor::Available(Point::new(20.0, 20.0));
        assert!(
            program
                .update(&mut state, &hover, bounds, hover_here)
                .is_none(),
            "hover after cancel published a pointer move with no button held"
        );
        let action = program.update(&mut state, &press, bounds, press_here);
        let published = action.and_then(|action| action.into_inner().0);
        assert!(
            matches!(published, Some(Message::Pen(PenMsg::PointerPressed(_)))),
            "a fresh press after cancel published {published:?}"
        );
    }

    #[test]
    fn a_pointer_move_without_a_held_press_cannot_erase_or_lase() {
        let mut pen = PenState {
            tool: PenTool::Laser,
            ..PenState::default()
        };
        pen.drag_point(at(0.2, 0.2), 0);
        assert!(
            pen.layer_ref().is_none_or(|layer| layer.lasers.is_empty()),
            "a hover move fed the laser with no button down"
        );

        let mut pen = PenState::default();
        draw_stroke(&mut pen, &[(0.2, 0.2), (0.25, 0.25)]);
        pen.tool = PenTool::Eraser;
        pen.drag_point(at(0.21, 0.21), 0);
        assert_eq!(
            pen.layer_ref().expect("layer").items.len(),
            1,
            "a hover move erased with no button down"
        );
    }

    #[test]
    fn focus_loss_cancels_the_text_edit_and_pointer_too() {
        let mut pen = PenState {
            armed: true,
            ..PenState::default()
        };
        pen.select_tool(PenTool::Text);
        pen.press(at(0.4, 0.4), 0);
        pen.text_input("draft".into());
        assert!(pen.pointer_down && pen.text_edit.is_some());
        pen.cancel_pointer();
        assert!(!pen.pointer_down);
        assert!(pen.text_edit.is_none(), "a cancelled text edit stayed open");
    }
}
