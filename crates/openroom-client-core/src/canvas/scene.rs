//! The per-scope canvas scene: committed objects, pages, undo, and the
//! ephemeral live-stroke / laser overlay.
//!
//! One [`CanvasScene`] serves one [`CanvasScope`]. A whiteboard scene
//! holds pages `0..MAX_WHITEBOARD_PAGES` — **0-based, exactly as the wire
//! carries them** (`page_count` 1..=10, `active_page < page_count`); a
//! screen-annotation scene holds a single page. Each page keeps its
//! objects in a `BTreeMap` keyed by `(z_order, author, local_seq)` with a
//! `HashMap` from [`ObjectId`] to `z_order` for O(1) lookup (the key
//! spells the id's fields out because the wire type has no `Ord`).
//! Pages are hard-capped at [`MAX_OBJECTS_PER_PAGE`] objects; a commit
//! past the cap is rejected cleanly (`false`), never evicting.
//!
//! Broadcast mapping for the caller (Turn 3), from the proto messages:
//!
//! - `BoardStateBroadcast` -> [`CanvasScene::apply_board_state`]
//!   (metadata only: page count, active page, revision; it carries no
//!   objects);
//! - reassembled snapshot objects -> [`CanvasScene::apply_board_snapshot`];
//! - `ObjectCommitBroadcast` -> [`CanvasScene::apply_commit_broadcast`]
//!   on the active page, or
//!   [`CanvasScene::apply_commit_broadcast_on_page`] when the broadcast's
//!   scope names a page other than the active one. Either way the live
//!   stroke for `(author, local_seq)` is evicted immediately;
//! - `ObjectEraseBroadcast` -> [`CanvasScene::apply_erase_broadcast`];
//! - `BoardClearBroadcast` -> [`CanvasScene::apply_clear`] (active page)
//!   or [`CanvasScene::apply_clear_on_page`].
//!
//! The `*_on_page` / `*_with_revision` variants exist because the wire
//! broadcasts carry a page and a revision that the short forms omit;
//! the short forms operate on the active page and leave the revision
//! alone except for commits, which raise it monotonically.
//!
//! Undo is per local author and per page. The caller records its own
//! commits with [`CanvasScene::note_local_commit`] (records made for any
//! other author are ignored when the local author is set) paired with
//! the commit broadcast that lands the object. [`CanvasScene::undo`]
//! returns an [`ObjectEraseRequest`] for the caller to send, removing
//! the object locally at once (the echoed erase broadcast then finds
//! nothing and is a harmless no-op); it skips entries whose object is no
//! longer live — erased by someone else, or wiped by a clear — without
//! pushing them to redo. [`CanvasScene::redo`] hands back the data to
//! re-commit; the caller allocates a fresh `local_seq`, records it with
//! `note_local_commit`, and commits it. A new local commit clears that
//! page's redo stack. History stacks cap at 100 entries each, oldest
//! dropped.
//!
//! Live strokes and laser trails are ephemeral overlay state keyed by
//! author, fed by the realtime deltas and expired by wall-clock age
//! against the caller's `now_ms` ([`LIVE_STROKE_TTL_MS`],
//! [`LASER_TTL_MS`]). Author tags ("who is drawing where") are the same
//! kind of ephemeral state, expiring after [`AUTHOR_TAG_TTL_MS`]. The
//! scene owns no clock.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use openroom_proto::canvas::{
    CanvasObjectData, CanvasScope, ClearMode, MAX_OBJECTS_PER_PAGE, MAX_STROKE_POINTS,
    MAX_WHITEBOARD_PAGES, NormPoint, ObjectId, StrokeStyle, ToolKind,
};

use super::hit_test::hit as object_hit;

/// How long a live (in-flight) stroke survives without a delta, in ms.
/// An age equal to this is expired.
pub const LIVE_STROKE_TTL_MS: u64 = 5_000;
/// How long a laser trail survives without a move, in ms.
pub const LASER_TTL_MS: u64 = 700;
/// How long an author tag survives without a refresh, in ms. An age
/// equal to this is expired.
pub const AUTHOR_TAG_TTL_MS: u64 = 1_500;
/// Points kept per laser trail; older points fall off the back.
pub const MAX_LASER_POINTS: usize = 16;
/// Hard cap on points accumulated into one live stroke preview.
pub const MAX_LIVE_STROKE_POINTS: usize = 8_192;
/// Per-author, per-page undo/redo history cap; the oldest entry drops.
pub const UNDO_HISTORY_CAP: usize = 100;

/// One committed canvas object: its identity, stacking position, the
/// board revision it landed at, and its payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasObject {
    pub id: ObjectId,
    pub z_order: u64,
    pub revision: u64,
    pub data: CanvasObjectData,
}

/// What [`CanvasScene::undo`] hands the caller: erase `target` on the
/// wire (the scene has already removed it locally; the echoed broadcast
/// is a no-op).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjectEraseRequest {
    pub target: ObjectId,
}

/// One in-flight stroke preview: points accumulated from deltas for
/// `(author, local_seq)` until the matching commit lands or the entry
/// expires ([`LIVE_STROKE_TTL_MS`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveStroke {
    pub id: ObjectId,
    pub tool: ToolKind,
    pub style: StrokeStyle,
    pub points: Vec<NormPoint>,
    pub updated_ms: u64,
}

/// One sender's recent laser positions (last [`MAX_LASER_POINTS`]),
/// expiring after [`LASER_TTL_MS`] without a move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaserTrail {
    pub points: Vec<NormPoint>,
    pub updated_ms: u64,
    pub last_seq: u32,
}

/// Ephemeral "who is drawing" tags for remote authors: one
/// `(author, anchor)` pair per author, expiring [`AUTHOR_TAG_TTL_MS`]
/// after the last note against the caller's `now_ms`. Expiry is
/// exclusive: a tag is active while `now_ms < noted_ms + TTL`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthorTagState {
    /// `(author, anchor, expiry_ms)`, one entry per author.
    tags: Vec<(u64, NormPoint, u64)>,
}

impl AuthorTagState {
    /// Note that `author` is at `anchor` at `now_ms`: inserts or
    /// refreshes the author's tag, expiring at `now_ms + TTL`.
    pub fn note(&mut self, author: u64, anchor: NormPoint, now_ms: u64) {
        let expires = now_ms.saturating_add(AUTHOR_TAG_TTL_MS);
        match self.tags.iter_mut().find(|tag| tag.0 == author) {
            Some(tag) => {
                tag.1 = anchor;
                tag.2 = expires;
            }
            None => self.tags.push((author, anchor, expires)),
        }
    }

    /// Whether any tag is unexpired at `now_ms`. Pure query.
    pub fn has_active(&self, now_ms: u64) -> bool {
        self.tags.iter().any(|tag| now_ms < tag.2)
    }

    /// Drop every tag expired at `now_ms`. Returns whether anything was
    /// removed.
    pub fn prune(&mut self, now_ms: u64) -> bool {
        let before = self.tags.len();
        self.tags.retain(|tag| now_ms < tag.2);
        self.tags.len() != before
    }

    /// The unexpired `(author, anchor)` tags at `now_ms`, in the order
    /// they were first noted. Pure query.
    pub fn active_tags(&self, now_ms: u64) -> Vec<(u64, NormPoint)> {
        self.tags
            .iter()
            .filter(|tag| now_ms < tag.2)
            .map(|tag| (tag.0, tag.1))
            .collect()
    }

    /// Drop every tag.
    pub fn clear(&mut self) {
        self.tags.clear();
    }
}

/// A read-only snapshot of the overlay at one instant: the active page's
/// committed objects in z-order (every author, unfiltered), the
/// unexpired live strokes and laser trails, and the active author tags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayProjection {
    pub objects: Vec<CanvasObjectData>,
    pub live_strokes: Vec<LiveStroke>,
    pub lasers: Vec<LaserTrail>,
    pub author_tags: Vec<(u64, NormPoint)>,
}

/// A full board replacement decoded from a reassembled snapshot:
/// objects per page (index 0 is page 0), the revision they were taken
/// at, and the active page. Pages beyond the 10-page wire cap and
/// objects beyond the per-page cap are dropped by
/// [`CanvasScene::apply_board_snapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardState {
    pub revision: u64,
    pub active_page: u8,
    pub pages: Vec<Vec<CanvasObject>>,
}

/// One whiteboard page: committed objects in z-order with O(1) lookup
/// by id. `number` is the 0-based wire page number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub number: u8,
    by_z: BTreeMap<(u64, u64, u32), CanvasObject>,
    by_id: HashMap<ObjectId, u64>,
}

impl Page {
    /// An empty page with the given 0-based number.
    pub fn new(number: u8) -> Self {
        Self {
            number,
            by_z: BTreeMap::new(),
            by_id: HashMap::new(),
        }
    }

    /// Object count on this page.
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Whether this page holds no objects.
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// The object with this id, if present.
    pub fn object(&self, id: ObjectId) -> Option<&CanvasObject> {
        let z = self.by_id.get(&id)?;
        self.by_z.get(&(*z, id.author, id.local_seq))
    }

    /// Whether an object with this id is on the page.
    pub fn contains(&self, id: ObjectId) -> bool {
        self.by_id.contains_key(&id)
    }

    /// All objects, ascending z-order (ties broken by author, then seq).
    pub fn objects_in_z_order(&self) -> Vec<&CanvasObject> {
        self.by_z.values().collect()
    }

    /// Insert an object. An existing id is replaced (its stacking
    /// position may move). A new id past [`MAX_OBJECTS_PER_PAGE`] is
    /// rejected (`false`) and nothing changes.
    pub fn insert(&mut self, object: CanvasObject) -> bool {
        if let Some(old_z) = self.by_id.get(&object.id).copied() {
            self.by_z
                .remove(&(old_z, object.id.author, object.id.local_seq));
        } else if self.by_id.len() >= MAX_OBJECTS_PER_PAGE {
            return false;
        }
        let key = (object.z_order, object.id.author, object.id.local_seq);
        self.by_id.insert(object.id, object.z_order);
        self.by_z.insert(key, object);
        true
    }

    /// Remove and return the object with this id, if present.
    pub fn remove(&mut self, id: ObjectId) -> Option<CanvasObject> {
        let z = self.by_id.remove(&id)?;
        self.by_z.remove(&(z, id.author, id.local_seq))
    }

    /// Remove every object on the page.
    pub fn clear(&mut self) {
        self.by_z.clear();
        self.by_id.clear();
    }
}

/// One undo/redo record: the object id plus the data needed to redo it.
#[derive(Clone, Debug)]
struct HistoryEntry {
    id: ObjectId,
    data: CanvasObjectData,
}

/// The canvas state for one scope: pages of committed objects, board
/// metadata, per-page local undo/redo history, and the ephemeral
/// live-stroke / laser overlay.
#[derive(Clone, Debug)]
pub struct CanvasScene {
    pub scope: CanvasScope,
    /// In-flight strokes by `(author, local_seq)`; evicted on the
    /// matching commit, expired by [`CanvasScene::prune_ephemeral`].
    pub live_strokes: HashMap<(u64, u32), LiveStroke>,
    /// Laser trails by sender id; last [`MAX_LASER_POINTS`] points each.
    pub lasers: HashMap<u64, LaserTrail>,
    /// Remote-author tags ("who is drawing where"), expiring after
    /// [`AUTHOR_TAG_TTL_MS`].
    pub author_tags: AuthorTagState,
    pages: Vec<Page>,
    active: u8,
    board_revision: u64,
    local_author: Option<u64>,
    is_open: bool,
    owner_id: Option<u64>,
    allow_draw: bool,
    undo_stacks: Vec<VecDeque<HistoryEntry>>,
    redo_stacks: Vec<VecDeque<HistoryEntry>>,
}

impl CanvasScene {
    /// A scene for `scope` with no objects, no local author, and board
    /// revision 0. A whiteboard scope naming page `p` (0-based) starts
    /// with pages `0..=p` present and `p` active; a screen-annotation
    /// scope starts with its single page.
    pub fn new(scope: CanvasScope) -> Self {
        let (page_count, active) = match scope {
            CanvasScope::Whiteboard { page } => {
                let p = page.min(MAX_WHITEBOARD_PAGES - 1);
                (usize::from(p) + 1, p)
            }
            CanvasScope::ScreenAnnotation { .. } => (1, 0),
        };
        let pages: Vec<Page> = (0..page_count).map(|i| Page::new(i as u8)).collect();
        let mut scene = Self {
            scope,
            live_strokes: HashMap::new(),
            lasers: HashMap::new(),
            author_tags: AuthorTagState::default(),
            pages,
            active,
            board_revision: 0,
            local_author: None,
            is_open: true,
            owner_id: None,
            allow_draw: true,
            undo_stacks: Vec::new(),
            redo_stacks: Vec::new(),
        };
        scene.sync_history_stacks();
        scene
    }

    /// A scene that knows which author is local, so
    /// [`CanvasScene::note_local_commit`] can refuse other authors'
    /// records. See [`CanvasScene::set_local_author`] to set it later.
    pub fn with_local_author(scope: CanvasScope, author: u64) -> Self {
        let mut scene = Self::new(scope);
        scene.local_author = Some(author);
        scene
    }

    /// Set (or replace) the local author id.
    pub fn set_local_author(&mut self, author: u64) {
        self.local_author = Some(author);
    }

    /// The local author id, if set.
    pub fn local_author(&self) -> Option<u64> {
        self.local_author
    }

    fn sync_history_stacks(&mut self) {
        self.undo_stacks
            .resize_with(self.pages.len(), VecDeque::new);
        self.undo_stacks.truncate(self.pages.len());
        self.redo_stacks
            .resize_with(self.pages.len(), VecDeque::new);
        self.redo_stacks.truncate(self.pages.len());
    }

    /// Current board revision (raised monotonically by commits and by
    /// board-state / snapshot application).
    pub fn revision(&self) -> u64 {
        self.board_revision
    }

    /// Whether the board is open, per the last board-state broadcast.
    pub fn board_open(&self) -> bool {
        self.is_open
    }

    /// Board owner id, per the last board-state broadcast.
    pub fn board_owner_id(&self) -> Option<u64> {
        self.owner_id
    }

    /// Whether ordinary participants may draw, per the last broadcast.
    pub fn allow_participants_draw(&self) -> bool {
        self.allow_draw
    }

    /// All pages, in page-number order. Never empty.
    pub fn pages(&self) -> &[Page] {
        &self.pages
    }

    /// How many pages currently exist (1..=10 whiteboard, 1 screen).
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// The page with this 0-based number, if it exists.
    pub fn page(&self, page: u8) -> Option<&Page> {
        self.pages.get(usize::from(page))
    }

    /// Active page number (0-based).
    pub fn active_page(&self) -> u8 {
        self.active
    }

    /// The active page object, if the active index is valid.
    pub fn active_page_obj(&self) -> Option<&Page> {
        self.pages.get(usize::from(self.active))
    }

    /// Make an existing page active. Returns false (and changes
    /// nothing) when the page does not exist.
    pub fn select_page(&mut self, page: u8) -> bool {
        if usize::from(page) < self.pages.len() {
            self.active = page;
            true
        } else {
            false
        }
    }

    /// Set the active page, clamped to the pages that exist. Returns
    /// the clamped page actually selected.
    pub fn set_active_page(&mut self, page: u8) -> u8 {
        if self.pages.is_empty() {
            self.pages.push(Page::new(0));
            self.sync_history_stacks();
        }
        let max_idx = (self.pages.len() - 1) as u8;
        self.active = page.min(max_idx);
        self.active
    }

    /// Append a new whiteboard page and make it active, returning its
    /// 0-based number. `None` at the [`MAX_WHITEBOARD_PAGES`] cap, and
    /// always `None` for a screen-annotation scene (one page only).
    pub fn add_page(&mut self) -> Option<u8> {
        if matches!(self.scope, CanvasScope::ScreenAnnotation { .. }) {
            return None;
        }
        if self.pages.len() >= usize::from(MAX_WHITEBOARD_PAGES) {
            return None;
        }
        let number = self.pages.len() as u8;
        self.pages.push(Page::new(number));
        self.sync_history_stacks();
        self.active = number;
        Some(number)
    }

    /// Grow the page list so `page` exists (whiteboard only, cap
    /// enforced). Used by commits that name a non-active page.
    fn ensure_page(&mut self, page: u8) -> bool {
        if page >= MAX_WHITEBOARD_PAGES {
            return false;
        }
        if matches!(self.scope, CanvasScope::ScreenAnnotation { .. }) && page != 0 {
            return false;
        }
        while self.pages.len() <= usize::from(page) {
            let number = self.pages.len() as u8;
            self.pages.push(Page::new(number));
        }
        self.sync_history_stacks();
        true
    }

    /// Apply board-state metadata (the `BoardStateBroadcast` fields):
    /// proves `page_count` pages exist (growing empty pages or dropping
    /// pages past the new count), clamps the active page into them, and
    /// raises the revision monotonically. Carries no objects; see
    /// [`CanvasScene::apply_board_snapshot`] for those.
    pub fn apply_board_state(
        &mut self,
        open: bool,
        active_page: u8,
        page_count: u8,
        owner_id: u64,
        allow_participants_draw: bool,
        revision: u64,
    ) {
        self.is_open = open;
        self.owner_id = Some(owner_id);
        self.allow_draw = allow_participants_draw;
        if revision > self.board_revision {
            self.board_revision = revision;
        }
        let target = if matches!(self.scope, CanvasScope::ScreenAnnotation { .. }) {
            1
        } else {
            usize::from(page_count.clamp(1, MAX_WHITEBOARD_PAGES))
        };
        self.pages.truncate(target);
        while self.pages.len() < target {
            let number = self.pages.len() as u8;
            self.pages.push(Page::new(number));
        }
        self.sync_history_stacks();
        self.active = active_page.min((target - 1) as u8);
    }

    /// Replace all committed state with a decoded snapshot. A snapshot
    /// older than the current revision is refused (`false`, nothing
    /// changes). On success the objects are replaced (caps enforced),
    /// undo/redo history, both ephemeral overlays and the author tags are
    /// cleared, and the revision and (clamped) active page are adopted.
    pub fn apply_board_snapshot(&mut self, state: BoardState) -> bool {
        if state.revision < self.board_revision {
            return false;
        }
        let mut page_objects = state.pages;
        if matches!(self.scope, CanvasScope::ScreenAnnotation { .. }) {
            page_objects.truncate(1);
        }
        let mut new_pages: Vec<Page> = Vec::new();
        for (i, objects) in page_objects
            .into_iter()
            .take(usize::from(MAX_WHITEBOARD_PAGES))
            .enumerate()
        {
            let mut page = Page::new(i as u8);
            for object in objects {
                page.insert(object);
            }
            new_pages.push(page);
        }
        if new_pages.is_empty() {
            new_pages.push(Page::new(0));
        }
        self.pages = new_pages;
        self.undo_stacks = vec![VecDeque::new(); self.pages.len()];
        self.redo_stacks = vec![VecDeque::new(); self.pages.len()];
        self.live_strokes.clear();
        self.lasers.clear();
        self.author_tags.clear();
        self.board_revision = state.revision;
        let max_idx = (self.pages.len() - 1) as u8;
        self.active = state.active_page.min(max_idx);
        true
    }

    fn commit_on_page(
        &mut self,
        page_idx: usize,
        id: ObjectId,
        z_order: u64,
        revision: u64,
        data: CanvasObjectData,
    ) -> bool {
        let valid = match &data {
            CanvasObjectData::Freehand { points, .. } => {
                !points.is_empty() && points.len() <= MAX_STROKE_POINTS
            }
            CanvasObjectData::Text { text, .. } => !text.is_empty(),
            CanvasObjectData::Arrow { .. } | CanvasObjectData::Rect { .. } => true,
        };
        if !valid {
            return false;
        }
        let object = CanvasObject {
            id,
            z_order,
            revision,
            data,
        };
        let Some(page) = self.pages.get_mut(page_idx) else {
            return false;
        };
        if !page.insert(object) {
            return false;
        }
        // The committed stroke replaces its live preview immediately.
        self.live_strokes.remove(&(id.author, id.local_seq));
        if revision > self.board_revision {
            self.board_revision = revision;
        }
        true
    }

    /// Apply a commit broadcast on the **active** page. The caller has
    /// already validated that the broadcast's scope is this scene's
    /// scope. Returns false when the payload is illegal (empty or
    /// over-long freehand points, empty text) or the page is at the
    /// [`MAX_OBJECTS_PER_PAGE`] cap. Re-committing an existing id
    /// replaces it.
    pub fn apply_commit_broadcast(
        &mut self,
        id: ObjectId,
        z_order: u64,
        revision: u64,
        data: CanvasObjectData,
    ) -> bool {
        let idx = usize::from(self.active);
        if idx >= self.pages.len() {
            return false;
        }
        self.commit_on_page(idx, id, z_order, revision, data)
    }

    /// Apply a commit broadcast on a named page (see the module docs).
    /// Grows the page list to reach a not-yet-existing whiteboard page;
    /// rejects pages at or past the cap, and any non-zero page for a
    /// screen-annotation scene.
    pub fn apply_commit_broadcast_on_page(
        &mut self,
        page: u8,
        id: ObjectId,
        z_order: u64,
        revision: u64,
        data: CanvasObjectData,
    ) -> bool {
        if !self.ensure_page(page) {
            return false;
        }
        self.commit_on_page(usize::from(page), id, z_order, revision, data)
    }

    /// Apply an erase broadcast: remove the target object from whichever
    /// page holds it. Returns whether anything was removed. Undo/redo
    /// stacks are *not* touched — their entries go stale lazily and are
    /// skipped by [`CanvasScene::undo`].
    pub fn apply_erase_broadcast(&mut self, target: ObjectId) -> bool {
        for page in &mut self.pages {
            if page.remove(target).is_some() {
                return true;
            }
        }
        false
    }

    /// [`CanvasScene::apply_erase_broadcast`] plus the broadcast's
    /// revision: the board revision is raised monotonically whether or
    /// not the target was still present (an undo already removed it
    /// locally, so the echo legitimately finds nothing).
    pub fn apply_erase_broadcast_with_revision(&mut self, target: ObjectId, revision: u64) -> bool {
        let removed = self.apply_erase_broadcast(target);
        if revision > self.board_revision {
            self.board_revision = revision;
        }
        removed
    }

    fn clear_page_objects(&mut self, page_idx: usize, mode: ClearMode, actor: u64) -> bool {
        match mode {
            ClearMode::ClearPage => {
                let page = &mut self.pages[page_idx];
                if page.is_empty() {
                    false
                } else {
                    page.clear();
                    true
                }
            }
            ClearMode::ClearMine => {
                let mine: Vec<ObjectId> = self.pages[page_idx]
                    .objects_in_z_order()
                    .iter()
                    .filter(|o| o.id.author == actor)
                    .map(|o| o.id)
                    .collect();
                let any = !mine.is_empty();
                for id in mine {
                    self.pages[page_idx].remove(id);
                }
                any
            }
            ClearMode::ClearViewers => self.clear_viewers_on_page(page_idx, actor),
        }
    }

    /// Screen-annotation "clear viewers": remove every object on the
    /// active page not authored by `presenter_id`, keeping the page index
    /// consistent (each removal updates it) and dropping the removed
    /// objects' undo entries. Returns whether anything was removed.
    ///
    /// A whiteboard scope behaves the same way (`presenter_id` is treated
    /// as the presenter); the SFU never broadcasts
    /// [`ClearMode::ClearViewers`] there, so this only matters for a
    /// malformed peer.
    pub fn clear_viewers(&mut self, presenter_id: u64) -> bool {
        let idx = usize::from(self.active);
        self.clear_viewers_on_page(idx, presenter_id)
    }

    fn clear_viewers_on_page(&mut self, page_idx: usize, presenter_id: u64) -> bool {
        let Some(page) = self.pages.get(page_idx) else {
            return false;
        };
        let removed: Vec<ObjectId> = page
            .objects_in_z_order()
            .iter()
            .filter(|o| o.id.author != presenter_id)
            .map(|o| o.id)
            .collect();
        if removed.is_empty() {
            return false;
        }
        let page = &mut self.pages[page_idx];
        for id in &removed {
            page.remove(*id);
        }
        // History entries for objects that no longer exist would be
        // skipped lazily by undo; here the clear is authoritative, so
        // drop them outright. Redo is left alone (an explicit redo may
        // re-add a viewer's object under a fresh id).
        let removed: HashSet<ObjectId> = removed.into_iter().collect();
        if let Some(stack) = self.undo_stacks.get_mut(page_idx) {
            stack.retain(|entry| !removed.contains(&entry.id));
        }
        true
    }

    /// Apply a board clear on the **active** page: `ClearPage` removes
    /// every object there, `ClearMine` only `actor`'s, `ClearViewers`
    /// every object not `actor`'s (the presenter; see
    /// [`CanvasScene::clear_viewers`], which also purges the removed
    /// objects' undo entries). Other history entries are not purged;
    /// stale entries are skipped lazily by undo. Returns whether
    /// anything was removed.
    pub fn apply_clear(&mut self, clear_mode: ClearMode, actor: u64) -> bool {
        let idx = usize::from(self.active);
        if idx >= self.pages.len() {
            return false;
        }
        self.clear_page_objects(idx, clear_mode, actor)
    }

    /// [`CanvasScene::apply_clear`] on a named page. A page that does
    /// not exist is a miss, not a page creation.
    pub fn apply_clear_on_page(&mut self, page: u8, clear_mode: ClearMode, actor: u64) -> bool {
        let idx = usize::from(page);
        if idx >= self.pages.len() {
            return false;
        }
        self.clear_page_objects(idx, clear_mode, actor)
    }

    /// [`CanvasScene::apply_clear`] plus the broadcast's revision
    /// (raised monotonically).
    pub fn apply_clear_with_revision(
        &mut self,
        clear_mode: ClearMode,
        actor: u64,
        revision: u64,
    ) -> bool {
        let cleared = self.apply_clear(clear_mode, actor);
        if revision > self.board_revision {
            self.board_revision = revision;
        }
        cleared
    }

    /// Look up an object on whichever page holds it.
    pub fn object(&self, id: ObjectId) -> Option<&CanvasObject> {
        self.pages.iter().find_map(|page| page.object(id))
    }

    /// Look up an object on a named page.
    pub fn object_on_page(&self, page: u8, id: ObjectId) -> Option<&CanvasObject> {
        self.page(page).and_then(|p| p.object(id))
    }

    /// Active-page objects in ascending z-order.
    pub fn objects_in_z_order(&self) -> Vec<&CanvasObject> {
        self.active_page_obj()
            .map_or_else(Vec::new, |p| p.objects_in_z_order())
    }

    /// Named-page objects in ascending z-order (empty for a page that
    /// does not exist).
    pub fn objects_in_z_order_on_page(&self, page: u8) -> Vec<&CanvasObject> {
        self.page(page)
            .map_or_else(Vec::new, |p| p.objects_in_z_order())
    }

    /// Record a commit by the local author for undo. Pair with the
    /// commit broadcast that lands the object (usually the local echo):
    /// this records history only and does not insert the object.
    /// Records naming any other author are ignored when a local author
    /// is set. A new local commit clears the page's redo stack.
    pub fn note_local_commit(&mut self, id: ObjectId, data: CanvasObjectData) {
        self.note_local_commit_on_page(self.active, id, data);
    }

    /// [`CanvasScene::note_local_commit`] on a named page. A page that
    /// does not exist yet records nothing.
    pub fn note_local_commit_on_page(&mut self, page: u8, id: ObjectId, data: CanvasObjectData) {
        if let Some(local) = self.local_author
            && id.author != local
        {
            return;
        }
        let idx = usize::from(page);
        if idx >= self.pages.len() {
            return;
        }
        let stack = &mut self.undo_stacks[idx];
        stack.push_back(HistoryEntry { id, data });
        if stack.len() > UNDO_HISTORY_CAP {
            stack.pop_front();
        }
        self.redo_stacks[idx].clear();
    }

    /// Undo the newest live local commit on the active page. Pops
    /// history entries until one names an object still live on this
    /// page (stale entries — erased by others, cleared, or already
    /// undone — are discarded without touching redo), removes that
    /// object locally, pushes it to redo, and returns the erase request
    /// for the caller to send. `None` when nothing live remains.
    pub fn undo(&mut self) -> Option<ObjectEraseRequest> {
        let idx = usize::from(self.active);
        if idx >= self.pages.len() || idx >= self.undo_stacks.len() {
            return None;
        }
        loop {
            let entry = self.undo_stacks[idx].pop_back()?;
            if self.pages[idx].object(entry.id).is_some() {
                self.pages[idx].remove(entry.id);
                let redo = &mut self.redo_stacks[idx];
                redo.push_back(entry.clone());
                if redo.len() > UNDO_HISTORY_CAP {
                    redo.pop_front();
                }
                return Some(ObjectEraseRequest { target: entry.id });
            }
        }
    }

    /// Redo the most recently undone commit on the active page:
    /// `(original_local_seq, data)` to re-commit. The returned seq is
    /// the undone object's, informational only — the caller allocates a
    /// **new** `local_seq`, then records
    /// ([`CanvasScene::note_local_commit`]) and commits it. Redo itself
    /// inserts nothing and pushes nothing back to undo. `None` when the
    /// redo stack is empty.
    pub fn redo(&mut self) -> Option<(u32, CanvasObjectData)> {
        let idx = usize::from(self.active);
        let entry = self.redo_stacks.get_mut(idx)?.pop_back()?;
        Some((entry.id.local_seq, entry.data))
    }

    /// [`CanvasScene::redo`] discarding the original seq hint: just the
    /// data to re-commit.
    pub fn redo_data(&mut self) -> Option<CanvasObjectData> {
        self.redo().map(|(_, data)| data)
    }

    /// Feed one live-stroke delta for `(author, local_seq)`. A start
    /// delta (or the first seen for the key) replaces any existing
    /// preview; later deltas append up to [`MAX_LIVE_STROKE_POINTS`]
    /// and refresh tool, style, and timestamp.
    // One delta is a flat record of independent fields; a struct would only
    // rename them at every call site.
    #[allow(clippy::too_many_arguments)]
    pub fn feed_live_stroke(
        &mut self,
        author: u64,
        local_seq: u32,
        tool: ToolKind,
        style: StrokeStyle,
        points: &[NormPoint],
        is_start: bool,
        now_ms: u64,
    ) {
        let key = (author, local_seq);
        if is_start || !self.live_strokes.contains_key(&key) {
            let kept: Vec<NormPoint> = points
                .iter()
                .take(MAX_LIVE_STROKE_POINTS)
                .copied()
                .collect();
            self.live_strokes.insert(
                key,
                LiveStroke {
                    id: ObjectId { author, local_seq },
                    tool,
                    style,
                    points: kept,
                    updated_ms: now_ms,
                },
            );
            return;
        }
        if let Some(stroke) = self.live_strokes.get_mut(&key) {
            for p in points {
                if stroke.points.len() >= MAX_LIVE_STROKE_POINTS {
                    break;
                }
                stroke.points.push(*p);
            }
            stroke.tool = tool;
            stroke.style = style;
            stroke.updated_ms = now_ms;
        }
    }

    /// Feed one laser position for `sender`: appends to the trail,
    /// keeping the last [`MAX_LASER_POINTS`] points and refreshing the
    /// trail's timestamp (and last seen sequence).
    ///
    /// Out-of-order and duplicated realtime packets are dropped: a sequence
    /// is accepted only when it is newer in wrapping order (the u32
    /// difference is non-zero and below 2^31), so a stale packet cannot
    /// append a stale point or extend the trail's TTL.
    pub fn feed_laser(&mut self, sender: u64, seq: u32, point: NormPoint, now_ms: u64) {
        // A fresh trail starts "one before" the first sequence so that first
        // packet is accepted by the wrapping-order check below.
        let trail = self.lasers.entry(sender).or_insert_with(|| LaserTrail {
            points: Vec::new(),
            updated_ms: now_ms,
            last_seq: seq.wrapping_sub(1),
        });
        let delta = seq.wrapping_sub(trail.last_seq);
        if delta == 0 || delta >= 1 << 31 {
            return;
        }
        trail.points.push(point);
        if trail.points.len() > MAX_LASER_POINTS {
            let drop = trail.points.len() - MAX_LASER_POINTS;
            trail.points.drain(..drop);
        }
        trail.updated_ms = now_ms;
        trail.last_seq = seq;
    }

    fn stroke_is_fresh(stroke: &LiveStroke, now_ms: u64) -> bool {
        !stroke.points.is_empty() && now_ms.saturating_sub(stroke.updated_ms) < LIVE_STROKE_TTL_MS
    }

    fn trail_is_fresh(trail: &LaserTrail, now_ms: u64) -> bool {
        !trail.points.is_empty() && now_ms.saturating_sub(trail.updated_ms) < LASER_TTL_MS
    }

    /// Expire every live stroke aged at least [`LIVE_STROKE_TTL_MS`],
    /// every laser trail aged at least [`LASER_TTL_MS`] (empty previews
    /// count as expired), and every author tag aged at least
    /// [`AUTHOR_TAG_TTL_MS`]. Returns whether anything was removed. A
    /// `now_ms` earlier than an entry's timestamp ages it by zero.
    pub fn prune_ephemeral(&mut self, now_ms: u64) -> bool {
        let before = self.live_strokes.len() + self.lasers.len();
        self.live_strokes
            .retain(|_, s| Self::stroke_is_fresh(s, now_ms));
        self.lasers.retain(|_, t| Self::trail_is_fresh(t, now_ms));
        let overlay_changed = self.live_strokes.len() + self.lasers.len() != before;
        let tags_changed = self.author_tags.prune(now_ms);
        overlay_changed || tags_changed
    }

    /// Whether any live stroke is unexpired at `now_ms`. Pure query:
    /// does not prune.
    pub fn has_live_strokes(&self, now_ms: u64) -> bool {
        self.live_strokes
            .values()
            .any(|s| Self::stroke_is_fresh(s, now_ms))
    }

    /// Whether any laser trail is active (unexpired) at `now_ms`.
    /// Pure query: does not prune.
    pub fn has_active_lasers(&self, now_ms: u64) -> bool {
        self.lasers
            .values()
            .any(|t| Self::trail_is_fresh(t, now_ms))
    }

    /// Whether the overlay loop needs to keep running at `now_ms`:
    /// any live stroke or any active laser.
    pub fn has_live_strokes_or_lasers(&self, now_ms: u64) -> bool {
        self.has_live_strokes(now_ms) || self.has_active_lasers(now_ms)
    }

    /// Note that a remote author is drawing at `anchor` now: refreshes
    /// their tag for [`AUTHOR_TAG_TTL_MS`].
    pub fn note_remote_author(&mut self, author: u64, anchor: NormPoint, now_ms: u64) {
        self.author_tags.note(author, anchor, now_ms);
    }

    /// Whether any author tag is unexpired at `now_ms`. Pure query:
    /// does not prune.
    pub fn has_active_author_tags(&self, now_ms: u64) -> bool {
        self.author_tags.has_active(now_ms)
    }

    /// A pure snapshot of the overlay at `now_ms`: the active page's
    /// committed objects in z-order (every author, unfiltered), the
    /// unexpired live strokes (by the orphan-expiry rule) and laser
    /// trails, and the active author tags. Never mutates the scene.
    pub fn overlay_objects(&self, now_ms: u64) -> OverlayProjection {
        let objects: Vec<CanvasObjectData> = self
            .objects_in_z_order()
            .into_iter()
            .map(|o| o.data.clone())
            .collect();
        let mut live_strokes: Vec<LiveStroke> = self
            .live_strokes
            .values()
            .filter(|s| Self::stroke_is_fresh(s, now_ms))
            .cloned()
            .collect();
        // HashMap iteration order is unspecified; sort for a stable frame.
        live_strokes.sort_by_key(|s| (s.id.author, s.id.local_seq));
        let mut lasers: Vec<LaserTrail> = self
            .lasers
            .values()
            .filter(|t| Self::trail_is_fresh(t, now_ms))
            .cloned()
            .collect();
        lasers.sort_by_key(|t| (t.updated_ms, t.last_seq));
        OverlayProjection {
            objects,
            live_strokes,
            lasers,
            author_tags: self.author_tags.active_tags(now_ms),
        }
    }

    /// Topmost object hit at a normalised point on the active page:
    /// highest z-order first (reverse-z priority). `None` when nothing
    /// is hit.
    pub fn hit_test(&self, p: NormPoint, eraser_radius_norm: f32) -> Option<ObjectId> {
        self.hit_test_on_page(self.active, p, eraser_radius_norm)
    }

    /// [`CanvasScene::hit_test`] on a named page.
    pub fn hit_test_on_page(
        &self,
        page: u8,
        p: NormPoint,
        eraser_radius_norm: f32,
    ) -> Option<ObjectId> {
        let page = self.page(page)?;
        for object in page.objects_in_z_order().iter().rev() {
            if object_hit(&object.data, p, eraser_radius_norm) {
                return Some(object.id);
            }
        }
        None
    }

    /// Alias for [`CanvasScene::hit_test`] (active page, topmost hit).
    pub fn topmost_at(&self, p: NormPoint, eraser_radius_norm: f32) -> Option<ObjectId> {
        self.hit_test(p, eraser_radius_norm)
    }

    /// Rasterise the active page (see [`super::export::render_page`]).
    /// An active page that does not exist renders blank.
    pub fn render_active_page(&self, width: u32, height: u32) -> Vec<u8> {
        match self.active_page_obj() {
            Some(page) => super::export::render_page(page, width, height),
            None => super::export::render_page(&Page::new(0), width, height),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_proto::canvas::ToolKind;

    const ME: u64 = 1001;
    const OTHER: u64 = 2002;
    const HOST: u64 = 3003;

    fn pt(x: f32, y: f32) -> NormPoint {
        NormPoint::from_f32(x, y)
    }

    fn id(author: u64, seq: u32) -> ObjectId {
        ObjectId {
            author,
            local_seq: seq,
        }
    }

    fn style(width_bp: u16) -> StrokeStyle {
        StrokeStyle {
            color_rgba: 0xFF00_00FF,
            width_bp,
        }
    }

    fn line(y: f32) -> CanvasObjectData {
        CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: style(20),
            points: vec![pt(0.1, y), pt(0.9, y)],
        }
    }

    fn arrow() -> CanvasObjectData {
        CanvasObjectData::Arrow {
            style: style(20),
            start: pt(0.1, 0.1),
            end: pt(0.9, 0.9),
        }
    }

    fn new_scene() -> CanvasScene {
        CanvasScene::with_local_author(CanvasScope::Whiteboard { page: 0 }, ME)
    }

    /// Commit one object the way the wire flow does: note it first when
    /// it is the local author's, then apply the broadcast.
    fn add(
        scene: &mut CanvasScene,
        author: u64,
        seq: u32,
        z: u64,
        revision: u64,
        data: CanvasObjectData,
    ) {
        let object_id = id(author, seq);
        if author == ME {
            scene.note_local_commit(object_id, data.clone());
        }
        assert!(
            scene.apply_commit_broadcast(object_id, z, revision, data),
            "commit {object_id:?} rejected"
        );
    }

    #[test]
    fn commit_broadcast_orders_objects_by_z() {
        let mut scene = new_scene();
        add(&mut scene, OTHER, 3, 30, 30, line(0.7));
        add(&mut scene, OTHER, 1, 10, 10, line(0.3));
        add(&mut scene, OTHER, 2, 20, 20, line(0.5));
        let seqs: Vec<u32> = scene
            .objects_in_z_order()
            .iter()
            .map(|o| o.id.local_seq)
            .collect();
        assert_eq!(seqs, vec![1, 2, 3]);
        assert_eq!(scene.revision(), 30);
        assert!(scene.object(id(OTHER, 2)).is_some());
        assert!(scene.object_on_page(0, id(OTHER, 1)).is_some());
        assert!(scene.object_on_page(1, id(OTHER, 1)).is_none());
    }

    #[test]
    fn commit_rejects_freehand_over_max_points_and_empty() {
        let mut scene = new_scene();
        let too_many = CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: style(20),
            points: vec![pt(0.5, 0.5); MAX_STROKE_POINTS + 1],
        };
        assert!(!scene.apply_commit_broadcast(id(OTHER, 1), 1, 1, too_many));
        let empty = CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: style(20),
            points: Vec::new(),
        };
        assert!(!scene.apply_commit_broadcast(id(OTHER, 2), 2, 2, empty));
        let at_max = CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: style(20),
            points: vec![pt(0.5, 0.5); MAX_STROKE_POINTS],
        };
        assert!(scene.apply_commit_broadcast(id(OTHER, 3), 3, 3, at_max));
        assert_eq!(scene.page(0).expect("page 0").len(), 1);
    }

    #[test]
    fn page_cap_rejects_new_but_allows_update() {
        let mut scene = new_scene();
        for seq in 0..MAX_OBJECTS_PER_PAGE as u32 {
            assert!(scene.apply_commit_broadcast(
                id(OTHER, seq),
                u64::from(seq),
                u64::from(seq) + 1,
                arrow(),
            ));
        }
        assert_eq!(scene.page(0).expect("page 0").len(), MAX_OBJECTS_PER_PAGE);
        // One more new object is cleanly refused...
        assert!(!scene.apply_commit_broadcast(id(OTHER, 9999), 9999, 9999, arrow()));
        assert_eq!(scene.page(0).expect("page 0").len(), MAX_OBJECTS_PER_PAGE);
        // ...but replacing an existing id at the cap still works.
        assert!(scene.apply_commit_broadcast(id(OTHER, 0), 7777, 8888, arrow()));
        assert_eq!(scene.page(0).expect("page 0").len(), MAX_OBJECTS_PER_PAGE);
        assert_eq!(scene.object(id(OTHER, 0)).expect("seq 0").z_order, 7777);
    }

    #[test]
    fn add_select_and_set_active_page_are_clamped() {
        // Wire pages are 0-based: 0..10.
        let mut scene = new_scene();
        assert_eq!(scene.active_page(), 0);
        assert_eq!(scene.add_page(), Some(1));
        assert_eq!(scene.active_page(), 1, "add_page activates the new page");
        assert_eq!(scene.add_page(), Some(2));
        assert!(scene.select_page(0));
        assert_eq!(scene.active_page(), 0);
        assert!(!scene.select_page(9), "page 9 does not exist yet");
        assert_eq!(scene.active_page(), 0, "failed select changes nothing");
        assert_eq!(scene.set_active_page(99), 2, "clamped to the last page");
        assert_eq!(scene.active_page(), 2);
        while scene.add_page().is_some() {}
        assert_eq!(scene.page_count(), MAX_WHITEBOARD_PAGES as usize);
        assert_eq!(scene.add_page(), None, "at the 10-page cap");
        assert_eq!(scene.set_active_page(5), 5);
    }

    #[test]
    fn whiteboard_scope_page_starts_with_pages_up_to_it() {
        let scene = CanvasScene::new(CanvasScope::Whiteboard { page: 2 });
        assert_eq!(scene.page_count(), 3);
        assert_eq!(scene.active_page(), 2);
    }

    #[test]
    fn screen_annotation_scene_has_single_page_and_rejects_add_page() {
        let mut scene = CanvasScene::new(CanvasScope::ScreenAnnotation { share_session: 42 });
        assert_eq!(scene.page_count(), 1);
        assert_eq!(scene.active_page(), 0);
        assert_eq!(scene.add_page(), None);
        assert!(!scene.select_page(1));
        assert_eq!(scene.set_active_page(9), 0);
        assert!(scene.apply_commit_broadcast_on_page(0, id(OTHER, 1), 1, 1, line(0.5)));
        assert!(!scene.apply_commit_broadcast_on_page(1, id(OTHER, 2), 2, 2, line(0.6)));
    }

    #[test]
    fn interleaved_authors_undo_only_local_and_redo_restores() {
        let mut scene = new_scene();
        let a1_data = line(0.3);
        add(&mut scene, ME, 1, 1, 1, a1_data.clone());
        add(&mut scene, OTHER, 1, 2, 2, line(0.5));
        add(&mut scene, ME, 2, 3, 3, line(0.7));

        // Undo removes only the local author's newest object.
        let req = scene.undo().expect("undo a2");
        assert_eq!(req.target, id(ME, 2));
        assert!(scene.object(id(ME, 2)).is_none());
        assert!(scene.object(id(OTHER, 1)).is_some());
        assert!(scene.object(id(ME, 1)).is_some());

        let req = scene.undo().expect("undo a1");
        assert_eq!(req.target, id(ME, 1));
        assert!(scene.object(id(ME, 1)).is_none());
        assert!(
            scene.object(id(OTHER, 1)).is_some(),
            "other author untouched"
        );

        // Redo hands back the data; the caller allocates a new seq.
        let (old_seq, data) = scene.redo().expect("redo a1");
        assert_eq!(old_seq, 1);
        assert_eq!(data, a1_data);
        let new_id = id(ME, 99);
        scene.note_local_commit(new_id, data.clone());
        assert!(scene.apply_commit_broadcast(new_id, 10, 10, data));
        assert!(
            scene.object(new_id).is_some(),
            "redo restored under the new id"
        );
        assert_eq!(scene.object(new_id).expect("redo").data, a1_data);
        // The redo commit is itself a new local commit: remaining redo
        // (a2) is cleared, and the redo is undoable.
        assert_eq!(scene.redo(), None);
        let req = scene.undo().expect("undo the redo");
        assert_eq!(req.target, new_id);
        assert!(scene.object(new_id).is_none());
    }

    #[test]
    fn note_local_commit_ignores_nonlocal_author() {
        let mut scene = new_scene();
        let data = line(0.5);
        assert!(scene.apply_commit_broadcast(id(OTHER, 1), 1, 1, data.clone()));
        // Even if the caller mistakenly notes the other author's commit,
        // the scene refuses to make it undoable.
        scene.note_local_commit(id(OTHER, 1), data);
        assert_eq!(scene.undo(), None);
        assert!(scene.object(id(OTHER, 1)).is_some());
    }

    #[test]
    fn undo_skips_entries_invalidated_by_host_clear_page() {
        let mut scene = new_scene();
        add(&mut scene, ME, 1, 1, 1, line(0.3));
        add(&mut scene, ME, 2, 2, 2, line(0.7));
        assert!(scene.apply_clear(ClearMode::ClearPage, HOST));
        assert!(scene.objects_in_z_order().is_empty());
        assert_eq!(scene.undo(), None, "stale entries skipped, nothing left");
        assert_eq!(scene.redo(), None, "skipped entries never reach redo");
        assert!(
            !scene.apply_clear(ClearMode::ClearPage, HOST),
            "already empty"
        );
    }

    #[test]
    fn undo_skips_entry_erased_by_another_author() {
        let mut scene = new_scene();
        add(&mut scene, ME, 1, 1, 1, line(0.3));
        assert!(scene.apply_erase_broadcast(id(ME, 1)));
        assert_eq!(scene.undo(), None);
        assert_eq!(scene.redo(), None);
    }

    #[test]
    fn clear_mine_removes_only_actor_objects_on_active_page() {
        let mut scene = new_scene();
        add(&mut scene, ME, 1, 1, 1, line(0.3));
        add(&mut scene, OTHER, 1, 2, 2, line(0.5));
        add(&mut scene, ME, 2, 3, 3, line(0.7));
        assert!(scene.apply_clear(ClearMode::ClearMine, ME));
        assert!(scene.object(id(ME, 1)).is_none());
        assert!(scene.object(id(ME, 2)).is_none());
        assert!(scene.object(id(OTHER, 1)).is_some());
        assert!(
            !scene.apply_clear(ClearMode::ClearMine, ME),
            "nothing of mine left"
        );
    }

    #[test]
    fn undo_history_cap_drops_oldest() {
        let mut scene = new_scene();
        for seq in 1..=101u32 {
            add(
                &mut scene,
                ME,
                seq,
                u64::from(seq),
                u64::from(seq),
                line(0.5),
            );
        }
        for expected in (2..=101u32).rev() {
            let req = scene.undo().expect("undo within cap");
            assert_eq!(req.target, id(ME, expected));
        }
        assert_eq!(scene.undo(), None, "seq 1 fell out of the 100-entry cap");
        assert!(
            scene.object(id(ME, 1)).is_some(),
            "uncapped-out object stays"
        );
        assert!(scene.object(id(ME, 2)).is_none());
    }

    #[test]
    fn laser_trail_ttl_flips_at_700_ms_and_caps_at_16_points() {
        let mut scene = new_scene();
        scene.feed_laser(OTHER, 1, pt(0.5, 0.5), 1000);
        assert!(scene.has_active_lasers(1000));
        assert!(scene.has_active_lasers(1699));
        assert!(!scene.has_active_lasers(1700), "age == TTL is expired");
        assert!(scene.has_live_strokes_or_lasers(1699));
        assert!(!scene.prune_ephemeral(1699));
        assert!(scene.prune_ephemeral(1700));
        assert!(!scene.has_active_lasers(1700));
        assert!(!scene.prune_ephemeral(1700), "second prune removes nothing");

        for i in 0..20u32 {
            scene.feed_laser(OTHER, i + 2, pt(i as f32 * 0.01, 0.5), 2000 + u64::from(i));
        }
        let trail = &scene.lasers[&OTHER];
        assert_eq!(trail.points.len(), MAX_LASER_POINTS);
        assert_eq!(trail.points[0], pt(0.04, 0.5), "oldest four fell off");
        assert_eq!(trail.last_seq, 21);
    }

    #[test]
    fn live_stroke_start_resets_delta_appends_and_commit_evicts() {
        let mut scene = new_scene();
        scene.feed_live_stroke(
            ME,
            9,
            ToolKind::Pen,
            style(20),
            &[pt(0.1, 0.1), pt(0.2, 0.2)],
            true,
            0,
        );
        scene.feed_live_stroke(ME, 9, ToolKind::Pen, style(20), &[pt(0.3, 0.3)], false, 10);
        assert_eq!(scene.live_strokes[&(ME, 9)].points.len(), 3);
        assert_eq!(scene.live_strokes[&(ME, 9)].updated_ms, 10);
        // A fresh start replaces the preview wholesale.
        scene.feed_live_stroke(ME, 9, ToolKind::Pen, style(20), &[pt(0.9, 0.9)], true, 20);
        assert_eq!(scene.live_strokes[&(ME, 9)].points, vec![pt(0.9, 0.9)]);
        // Matching commit evicts immediately, TTL notwithstanding.
        add(&mut scene, ME, 9, 1, 1, line(0.9));
        assert!(!scene.live_strokes.contains_key(&(ME, 9)));
        assert!(!scene.has_live_strokes(20));
    }

    #[test]
    fn orphan_live_stroke_expires_at_5000_ms() {
        let mut scene = new_scene();
        scene.feed_live_stroke(
            OTHER,
            4,
            ToolKind::Pen,
            style(20),
            &[pt(0.1, 0.1)],
            true,
            1000,
        );
        assert!(scene.has_live_strokes(5999));
        assert!(!scene.has_live_strokes(6000));
        assert!(!scene.prune_ephemeral(5999));
        assert!(scene.prune_ephemeral(6000));
        assert!(!scene.live_strokes.contains_key(&(OTHER, 4)));
        assert!(!scene.has_live_strokes_or_lasers(6000));
    }

    #[test]
    fn hit_test_returns_topmost_reverse_z() {
        let mut scene = new_scene();
        add(&mut scene, OTHER, 1, 1, 1, line(0.5));
        add(&mut scene, ME, 1, 2, 2, line(0.5));
        let p = pt(0.5, 0.5);
        assert_eq!(scene.hit_test(p, 0.0), Some(id(ME, 1)), "higher z wins");
        assert_eq!(scene.topmost_at(p, 0.0), Some(id(ME, 1)));
        assert!(scene.apply_erase_broadcast(id(ME, 1)));
        assert_eq!(scene.hit_test(p, 0.0), Some(id(OTHER, 1)), "next one down");
        assert_eq!(scene.hit_test(pt(0.5, 0.9), 0.0), None);
    }

    #[test]
    fn commit_on_named_page_places_object_there() {
        let mut scene = new_scene();
        assert!(scene.apply_commit_broadcast_on_page(2, id(OTHER, 5), 1, 1, line(0.5)));
        assert_eq!(scene.page_count(), 3, "pages grew to reach page 2");
        assert_eq!(scene.active_page(), 0, "active page did not move");
        assert!(scene.objects_in_z_order().is_empty());
        assert!(scene.object_on_page(2, id(OTHER, 5)).is_some());
        assert!(
            scene.object(id(OTHER, 5)).is_some(),
            "global lookup finds it"
        );
        assert!(!scene.apply_commit_broadcast_on_page(
            MAX_WHITEBOARD_PAGES,
            id(OTHER, 6),
            2,
            2,
            line(0.6)
        ));
        // Erase searches every page.
        assert!(scene.apply_erase_broadcast(id(OTHER, 5)));
        assert!(!scene.apply_erase_broadcast(id(OTHER, 5)));
    }

    #[test]
    fn board_state_broadcast_grows_pages_and_clamps_active() {
        let mut scene = new_scene();
        add(&mut scene, ME, 1, 1, 1, line(0.3));
        scene.apply_board_state(true, 5, 3, HOST, true, 50);
        assert_eq!(scene.page_count(), 3);
        assert_eq!(scene.active_page(), 2, "active clamped into page_count");
        assert_eq!(scene.revision(), 50);
        assert_eq!(scene.board_owner_id(), Some(HOST));
        assert!(scene.board_open());
        assert!(
            scene.object(id(ME, 1)).is_some(),
            "existing pages keep objects"
        );
        scene.apply_board_state(false, 0, 1, HOST, false, 40);
        assert_eq!(scene.page_count(), 1);
        assert_eq!(scene.revision(), 50, "revision never goes backwards");
        assert!(!scene.board_open());
        assert!(!scene.allow_participants_draw());
    }

    #[test]
    fn board_snapshot_replaces_state_and_rejects_stale_revision() {
        let mut scene = new_scene();
        add(&mut scene, ME, 1, 1, 3, line(0.3));
        scene.feed_laser(OTHER, 1, pt(0.5, 0.5), 1000);
        scene.note_remote_author(OTHER, pt(0.5, 0.5), 1000);

        let stale = BoardState {
            revision: 2,
            active_page: 0,
            pages: vec![Vec::new()],
        };
        assert!(
            !scene.apply_board_snapshot(stale),
            "older than current revision"
        );
        assert!(
            scene.object(id(ME, 1)).is_some(),
            "stale snapshot changed nothing"
        );
        assert!(
            scene.has_active_author_tags(1000),
            "stale snapshot keeps author tags"
        );

        let snap_obj = CanvasObject {
            id: id(OTHER, 5),
            z_order: 1,
            revision: 10,
            data: line(0.4),
        };
        let snap_obj_p1 = CanvasObject {
            id: id(OTHER, 6),
            z_order: 1,
            revision: 10,
            data: line(0.6),
        };
        assert!(scene.apply_board_snapshot(BoardState {
            revision: 10,
            active_page: 9,
            pages: vec![vec![snap_obj], vec![snap_obj_p1]],
        }));
        assert_eq!(scene.revision(), 10);
        assert_eq!(scene.active_page(), 1, "clamped to the last snapshot page");
        assert!(scene.object(id(ME, 1)).is_none(), "old objects replaced");
        assert!(scene.object(id(OTHER, 5)).is_some());
        assert!(scene.object_on_page(1, id(OTHER, 6)).is_some());
        assert_eq!(scene.undo(), None, "history reset by the snapshot");
        assert!(!scene.has_active_lasers(1000), "ephemeral overlay cleared");
        assert!(
            !scene.has_active_author_tags(1000),
            "author tags cleared by the snapshot"
        );
    }

    #[test]
    fn clear_viewers_keeps_presenter_and_prunes_undo() {
        let mut scene = new_scene();
        add(&mut scene, ME, 1, 1, 1, line(0.3));
        add(&mut scene, OTHER, 1, 2, 2, line(0.5));
        add(&mut scene, ME, 2, 3, 3, line(0.7));
        assert_eq!(scene.page(0).expect("page 0").len(), 3);

        assert!(scene.clear_viewers(ME));
        assert!(scene.object(id(ME, 1)).is_some());
        assert!(scene.object(id(ME, 2)).is_some());
        assert!(scene.object(id(OTHER, 1)).is_none());
        assert_eq!(scene.page(0).expect("page 0").len(), 2);

        // The viewer's undo entry is pruned; the presenter's remain.
        let req = scene.undo().expect("undo presenter commit 2");
        assert_eq!(req.target, id(ME, 2));
        let req = scene.undo().expect("undo presenter commit 1");
        assert_eq!(req.target, id(ME, 1));
        assert_eq!(scene.undo(), None, "the pruned viewer entry is gone");
        // Nothing left to clear.
        assert!(!scene.clear_viewers(ME));
    }

    #[test]
    fn clear_viewers_prunes_the_removed_authors_undo_entries() {
        let mut scene = new_scene(); // local author ME
        add(&mut scene, ME, 1, 1, 1, line(0.3));
        add(&mut scene, OTHER, 1, 2, 2, line(0.5));
        add(&mut scene, ME, 2, 3, 3, line(0.7));
        // The presenter is OTHER: every local commit belongs to a viewer.
        assert!(scene.clear_viewers(OTHER));
        assert!(scene.object(id(ME, 1)).is_none());
        assert!(scene.object(id(ME, 2)).is_none());
        assert!(scene.object(id(OTHER, 1)).is_some());
        assert_eq!(scene.undo(), None, "removed objects' entries were pruned");
    }

    #[test]
    fn apply_clear_viewers_delegates_with_actor_as_presenter() {
        let mut scene = new_scene();
        add(&mut scene, HOST, 1, 1, 1, line(0.3));
        add(&mut scene, OTHER, 1, 2, 2, line(0.5));
        assert!(scene.apply_clear(ClearMode::ClearViewers, HOST));
        assert!(scene.object(id(HOST, 1)).is_some());
        assert!(scene.object(id(OTHER, 1)).is_none());

        // The named-page form acts on that page, not the active one.
        assert!(scene.apply_commit_broadcast_on_page(2, id(OTHER, 2), 3, 3, line(0.6)));
        assert!(scene.apply_commit_broadcast_on_page(2, id(HOST, 2), 4, 4, line(0.8)));
        assert!(scene.apply_clear_on_page(2, ClearMode::ClearViewers, OTHER));
        assert!(scene.object(id(OTHER, 2)).is_some());
        assert!(scene.object(id(HOST, 2)).is_none());
    }

    #[test]
    fn author_tag_expires_at_exactly_1500_ms() {
        let mut tags = AuthorTagState::default();
        assert!(!tags.has_active(0));
        tags.note(OTHER, pt(0.25, 0.5), 1000);
        assert!(tags.has_active(1000));
        assert!(tags.has_active(2499), "age 1499 is still active");
        assert!(!tags.has_active(2500), "age == TTL is expired");
        assert_eq!(tags.active_tags(2499), vec![(OTHER, pt(0.25, 0.5))]);
        assert!(tags.active_tags(2500).is_empty());
        assert!(!tags.prune(2499));
        assert!(tags.prune(2500));
        assert!(!tags.prune(2500), "second prune removes nothing");
        // A refresh moves the expiry; one tag per author.
        tags.note(OTHER, pt(0.5, 0.5), 3000);
        tags.note(OTHER, pt(0.75, 0.75), 3000);
        assert_eq!(tags.active_tags(4499), vec![(OTHER, pt(0.75, 0.75))]);
        assert!(!tags.has_active(4500));
        tags.note(ME, pt(0.1, 0.1), 5000);
        assert_eq!(tags.active_tags(5000).len(), 1);
        tags.clear();
        assert!(!tags.has_active(5000));
        assert!(tags.active_tags(5000).is_empty());
    }

    #[test]
    fn prune_ephemeral_also_prunes_author_tags() {
        let mut scene = new_scene();
        scene.note_remote_author(OTHER, pt(0.5, 0.5), 1000);
        assert!(scene.has_active_author_tags(2499));
        assert!(!scene.has_active_author_tags(2500));
        assert!(!scene.prune_ephemeral(2499));
        assert!(scene.prune_ephemeral(2500));
        assert!(!scene.has_active_author_tags(2500));
    }

    #[test]
    fn overlay_projection_includes_remote_objects_and_fresh_ephemera_only() {
        let mut scene = new_scene();
        add(&mut scene, OTHER, 1, 10, 10, line(0.5));
        add(&mut scene, ME, 1, 20, 20, line(0.6));
        scene.feed_live_stroke(
            OTHER,
            7,
            ToolKind::Pen,
            style(20),
            &[pt(0.2, 0.2)],
            true,
            1000,
        );
        scene.feed_laser(OTHER, 1, pt(0.5, 0.5), 1000);
        scene.note_remote_author(OTHER, pt(0.3, 0.3), 1000);

        let overlay = scene.overlay_objects(1000);
        // Every author's objects, in z-order, unfiltered.
        assert_eq!(overlay.objects, vec![line(0.5), line(0.6)]);
        assert_eq!(overlay.live_strokes.len(), 1);
        assert_eq!(overlay.live_strokes[0].id, id(OTHER, 7));
        assert_eq!(overlay.lasers.len(), 1);
        assert_eq!(overlay.author_tags, vec![(OTHER, pt(0.3, 0.3))]);
        // Pure snapshot: the scene still holds everything.
        assert_eq!(scene.page(0).expect("page 0").len(), 2);

        // Past every TTL (stroke 5000, laser 700, tag 1500) only the
        // committed objects remain.
        let overlay = scene.overlay_objects(6000);
        assert_eq!(overlay.objects.len(), 2);
        assert!(overlay.live_strokes.is_empty());
        assert!(overlay.lasers.is_empty());
        assert!(overlay.author_tags.is_empty());
    }
}
