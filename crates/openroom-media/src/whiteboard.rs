//! Per-room authoritative whiteboard state for the SFU (Turn 2, Track C).
//!
//! This module is the sticky state behind the canvas wire format in
//! `openroom_proto::canvas`. The SFU (`crate::sfu`) owns one
//! [`WhiteboardRoomState`] per room, keyed by the room id carried on the
//! accepted media session, and applies every accepted client op here before
//! fanning the SFU-stamped broadcast out. Authorship is never taken from a
//! payload: the caller passes the actor id the SFU derived from the sender's
//! authenticated participant label (`sender_id_for_participant`), and that is
//! the author/actor stamped into every broadcast and stored as the owner.
//!
//! Bounds, so a hostile or broken peer cannot grow memory without limit:
//!
//! * at most `MAX_WHITEBOARD_PAGES` (10) pages and `MAX_OBJECTS_PER_PAGE`
//!   (2000) objects per page -- a commit past the cap is refused, never
//!   stored or queued;
//! * one object lookup index (`HashMap<ObjectId, (page, position)>`) kept
//!   beside the per-page ordered vectors, so commit/erase are O(1) to find
//!   and the vectors stay in z-order for snapshot replay;
//! * snapshots are all-or-nothing and capped at
//!   `MAX_SNAPSHOT_CHUNKS * MAX_SNAPSHOT_CHUNK_BYTES` framed bytes (2 MiB):
//!   see [`WhiteboardRoomState::build_snapshot_stream`].
//!
//! Permission model (the SFU has no host/presenter notion of its own -- the
//! room roster lives in `openroom-app`; so the "host" exception in the
//! Turn-2 brief collapses to the board owner here, documented where it
//! matters): every participant may draw while
//! `allow_participants_draw` is set; when it is cleared only the owner may
//! commit/erase/clear/select/add pages. Board ownership passes to nobody on
//! owner disconnect (`owner_id == 0`): the SFU's reap path clears it (see
//! `crate::sfu`), and an ownerless board may be managed and drawn on by any
//! seated participant so the board is never trapped behind a departed owner.
//!
//! Stage arbiter: a whiteboard and an authorized screen share never coexist
//! in one room. [`WhiteboardRoomState::apply_open`] refuses to open while a
//! screen is authorized in the room, and
//! [`WhiteboardRoomState::on_screen_authorized`] closes an open board when a
//! screen becomes authorized (pages preserved). The media plane enforces
//! this rather than stopping a capture because the SFU cannot reach into a
//! publisher's capture/encoder pipeline to halt it -- and must not need the
//! presenter's cooperation or a race against frames already in flight. The
//! SFU already gates screen RTP here, so it is the one place that can swap
//! the stage atomically for every viewer: the board overlay closes, the
//! screen (already authorized) is what leaves the SFU.

use std::collections::HashMap;
use std::time::Instant;

use openroom_proto::canvas::{
    CanvasObjectData, CanvasScope, ClearMode, MAX_OBJECTS_PER_PAGE, MAX_SNAPSHOT_CHUNK_BYTES,
    MAX_SNAPSHOT_CHUNKS, MAX_WHITEBOARD_PAGES, ObjectId, RESYNC_DOMAIN_SCREEN_ANNOTATION,
    encode_board_state_broadcast, encode_object_commit_broadcast,
};
use openroom_proto::files::RESYNC_DOMAIN_FILES;

/// Why a whiteboard op was refused. The SFU maps each variant to a DEBUG
/// line and a counter; none of them disconnects the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WbReject {
    /// The actor may not do this (draw disabled for non-owners, or a
    /// control action reserved to the owner on an owned board).
    PermissionDenied,
    /// Opening the board while a screen share is authorized in the room.
    ScreenActive,
    /// A sticky op on a board that is not open (never opened, or closed by
    /// its owner or the stage arbiter). Pages survive a close; nothing
    /// mutates a closed board.
    BoardClosed,
    /// `AddPage` on a board already at `MAX_WHITEBOARD_PAGES`.
    PageLimit,
    /// A page at or past `page_count`.
    BadPage,
    /// A commit to a page already holding `MAX_OBJECTS_PER_PAGE` objects.
    PageFull,
    /// A commit whose `ObjectId` is already on the board.
    DuplicateObject,
    /// An erase naming an object that is not on the board (or not on the
    /// page the erase claims).
    ObjectNotFound,
    /// A sticky op scoped to a screen annotation: sticky state is
    /// whiteboard-only (live laser/stroke deltas still relay for screen
    /// scopes; only committed storage is whiteboard pages).
    ScreenScope,
}

/// What an accepted control op did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WbOutcome {
    /// State changed; carries the new revision the broadcast must name.
    Changed(u64),
    /// `Open` on an open board / `Close` on a closed one: no state
    /// change, no revision bump, no broadcast (Turn-2 brief s11).
    NoOp,
}

/// The authoritative whiteboard of one room.
#[derive(Clone, Debug)]
pub struct WhiteboardRoomState {
    pub open: bool,
    pub active_page: u8,
    pub page_count: u8,
    /// FNV-1a64 of the opener's label, or 0 when no participant owns the
    /// board (never opened, or the owner's last leg was reaped).
    pub owner_id: u64,
    pub allow_participants_draw: bool,
    /// Monotonic; bumped on every accepted change.
    pub revision: u64,
    pub next_z_order: u64,
    /// Per-page committed objects in z-order: `(ObjectId, z, data)`.
    /// `pages.len() == page_count` at all times.
    pages: Vec<Vec<(ObjectId, u64, CanvasObjectData)>>,
    /// ObjectId -> (page, position in that page's vec). Maintained beside
    /// `pages` on every commit/erase/clear so lookup is O(1).
    index: HashMap<ObjectId, (u8, usize)>,
}

impl Default for WhiteboardRoomState {
    fn default() -> Self {
        Self::new()
    }
}

impl WhiteboardRoomState {
    pub fn new() -> Self {
        Self {
            open: false,
            active_page: 0,
            page_count: 1,
            owner_id: 0,
            allow_participants_draw: true,
            revision: 0,
            next_z_order: 0,
            pages: vec![Vec::new()],
            index: HashMap::new(),
        }
    }

    /// Whether a late joiner needs anything: the board is open, or any
    /// object was ever committed (pages survive a close).
    pub fn has_snapshot_content(&self) -> bool {
        self.open || self.pages.iter().any(|page| !page.is_empty())
    }

    pub fn total_objects(&self) -> usize {
        self.pages.iter().map(Vec::len).sum()
    }

    pub fn page_object_count(&self, page: u8) -> usize {
        self.pages.get(usize::from(page)).map_or(0, Vec::len)
    }

    /// Whether `actor` may run owner-reserved control (open/close/
    /// set-allow). An ownerless board is manageable by any seated
    /// participant -- the departed-owner rule (brief s9).
    pub fn is_manager(&self, actor: u64) -> bool {
        self.owner_id == 0 || actor == self.owner_id
    }

    /// Whether `actor` may commit/erase/clear. Ownerless boards are
    /// drawable by anyone (brief s9: the board must not be trapped), as is
    /// any board while `allow_participants_draw` is set.
    pub fn can_draw(&self, actor: u64) -> bool {
        self.allow_participants_draw || self.owner_id == 0 || actor == self.owner_id
    }

    fn changed(&mut self) -> WbOutcome {
        self.revision = self.revision.wrapping_add(1);
        WbOutcome::Changed(self.revision)
    }

    pub fn apply_open(&mut self, actor: u64, screen_active: bool) -> Result<WbOutcome, WbReject> {
        if self.open {
            return Ok(WbOutcome::NoOp);
        }
        // Stage arbiter (a): never open over an authorized screen.
        if screen_active {
            return Err(WbReject::ScreenActive);
        }
        if !self.is_manager(actor) {
            return Err(WbReject::PermissionDenied);
        }
        self.open = true;
        if self.owner_id == 0 {
            self.owner_id = actor;
        }
        Ok(self.changed())
    }

    pub fn apply_close(&mut self, actor: u64) -> Result<WbOutcome, WbReject> {
        if !self.open {
            return Ok(WbOutcome::NoOp);
        }
        if !self.is_manager(actor) {
            return Err(WbReject::PermissionDenied);
        }
        self.open = false;
        Ok(self.changed())
    }

    /// Stage arbiter (b): a screen became authorized, so an open board
    /// closes. Pages and objects are preserved for a later reopen.
    /// Returns `true` when the board was open and is now closed (the
    /// caller broadcasts the new state).
    pub fn on_screen_authorized(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        let _ = self.changed();
        true
    }

    /// The owner left for good: clear ownership so the board is not
    /// trapped. Returns `true` when an owner was cleared (the caller
    /// broadcasts the new state).
    pub fn on_owner_gone(&mut self) -> bool {
        if self.owner_id == 0 {
            return false;
        }
        self.owner_id = 0;
        let _ = self.changed();
        true
    }

    pub fn apply_add_page(&mut self, actor: u64) -> Result<WbOutcome, WbReject> {
        if !self.open {
            return Err(WbReject::BoardClosed);
        }
        if !self.can_draw(actor) {
            return Err(WbReject::PermissionDenied);
        }
        if self.page_count >= MAX_WHITEBOARD_PAGES {
            return Err(WbReject::PageLimit);
        }
        self.page_count += 1;
        self.pages.push(Vec::new());
        Ok(self.changed())
    }

    pub fn apply_select_page(&mut self, actor: u64, page: u8) -> Result<WbOutcome, WbReject> {
        if !self.open {
            return Err(WbReject::BoardClosed);
        }
        if !self.can_draw(actor) {
            return Err(WbReject::PermissionDenied);
        }
        if page >= self.page_count {
            return Err(WbReject::BadPage);
        }
        self.active_page = page;
        Ok(self.changed())
    }

    pub fn apply_set_allow(&mut self, actor: u64, allow: bool) -> Result<WbOutcome, WbReject> {
        if !self.is_manager(actor) {
            return Err(WbReject::PermissionDenied);
        }
        self.allow_participants_draw = allow;
        Ok(self.changed())
    }

    /// Commit one object authored by `actor` (SFU-stamped, never from the
    /// payload) to `scope`'s page. On success returns `(z_order,
    /// revision)` for the broadcast.
    pub fn commit(
        &mut self,
        actor: u64,
        scope: CanvasScope,
        local_seq: u32,
        data: CanvasObjectData,
    ) -> Result<(u64, u64), WbReject> {
        let page = whiteboard_page(scope)?;
        if !self.open {
            return Err(WbReject::BoardClosed);
        }
        if !self.can_draw(actor) {
            return Err(WbReject::PermissionDenied);
        }
        let page_idx = usize::from(page);
        if page_idx >= self.pages.len() {
            return Err(WbReject::BadPage);
        }
        let id = ObjectId {
            author: actor,
            local_seq,
        };
        if self.index.contains_key(&id) {
            return Err(WbReject::DuplicateObject);
        }
        if self.pages[page_idx].len() >= MAX_OBJECTS_PER_PAGE {
            return Err(WbReject::PageFull);
        }
        let z = self.next_z_order;
        self.next_z_order = self.next_z_order.wrapping_add(1);
        let pos = self.pages[page_idx].len();
        self.pages[page_idx].push((id, z, data));
        self.index.insert(id, (page, pos));
        let _ = self.changed();
        Ok((z, self.revision))
    }

    /// Erase `target` (addressed by its author/seq, which is data, not
    /// authorship). The scope page must be the page the object lives on.
    pub fn erase(
        &mut self,
        actor: u64,
        scope: CanvasScope,
        target: ObjectId,
    ) -> Result<u64, WbReject> {
        let page = whiteboard_page(scope)?;
        if !self.open {
            return Err(WbReject::BoardClosed);
        }
        if !self.can_draw(actor) {
            return Err(WbReject::PermissionDenied);
        }
        let Some(&(object_page, pos)) = self.index.get(&target) else {
            return Err(WbReject::ObjectNotFound);
        };
        if object_page != page {
            return Err(WbReject::ObjectNotFound);
        }
        self.remove_at(page, pos);
        let _ = self.changed();
        Ok(self.revision)
    }

    /// Clear `scope`'s page: `ClearMine` removes only `actor`'s objects,
    /// `ClearPage` removes all of them. Returns `(revision, removed)`;
    /// `removed == 0` is a no-op the caller does not broadcast.
    pub fn clear(
        &mut self,
        actor: u64,
        scope: CanvasScope,
        mode: ClearMode,
    ) -> Result<(u64, usize), WbReject> {
        let page = whiteboard_page(scope)?;
        if !self.open {
            return Err(WbReject::BoardClosed);
        }
        if !self.can_draw(actor) {
            return Err(WbReject::PermissionDenied);
        }
        let page_idx = usize::from(page);
        let Some(objects) = self.pages.get_mut(page_idx) else {
            return Err(WbReject::BadPage);
        };
        let removed = match mode {
            ClearMode::ClearPage => objects.len(),
            ClearMode::ClearMine => objects
                .iter()
                .filter(|(id, _, _)| id.author == actor)
                .count(),
            // ClearViewers is an annotation-layer mode. The SFU refuses it on
            // a whiteboard scope before dispatch (counted wb_rejected_invalid);
            // the state API stays total for every wire mode regardless.
            ClearMode::ClearViewers => return Err(WbReject::PermissionDenied),
        };
        if removed == 0 {
            return Ok((self.revision, 0));
        }
        match mode {
            ClearMode::ClearPage => {
                let ids: Vec<ObjectId> = objects.drain(..).map(|(id, _, _)| id).collect();
                for id in ids {
                    self.index.remove(&id);
                }
            }
            ClearMode::ClearMine => {
                let gone: Vec<ObjectId> = objects
                    .iter()
                    .filter(|(id, _, _)| id.author == actor)
                    .map(|(id, _, _)| *id)
                    .collect();
                objects.retain(|(id, _, _)| id.author != actor);
                for id in gone {
                    self.index.remove(&id);
                }
                self.reindex_page(page);
            }
            // Statically unreachable: the count match above returned for it.
            ClearMode::ClearViewers => {}
        }
        let _ = self.changed();
        Ok((self.revision, removed))
    }

    fn remove_at(&mut self, page: u8, pos: usize) {
        let page_idx = usize::from(page);
        if page_idx >= self.pages.len() || pos >= self.pages[page_idx].len() {
            return;
        }
        let (id, _, _) = self.pages[page_idx].remove(pos);
        self.index.remove(&id);
        self.reindex_page(page);
    }

    /// Rewrite the index positions of one page after a removal shifted
    /// them. O(page size), bounded by `MAX_OBJECTS_PER_PAGE`.
    fn reindex_page(&mut self, page: u8) {
        let page_idx = usize::from(page);
        let Some(objects) = self.pages.get(page_idx) else {
            return;
        };
        let positions: Vec<(ObjectId, usize)> = objects
            .iter()
            .enumerate()
            .map(|(pos, (id, _, _))| (*id, pos))
            .collect();
        for (id, pos) in positions {
            self.index.insert(id, (page, pos));
        }
    }

    /// The wire state broadcast for this board (owner from state).
    pub fn encode_state_broadcast(&self) -> Vec<u8> {
        encode_board_state_broadcast(
            self.open,
            self.active_page,
            self.page_count,
            self.owner_id,
            self.allow_participants_draw,
            self.revision,
        )
    }

    /// The framed snapshot byte stream for a late joiner: a concatenation
    /// of `u16` LE length-prefixed complete canvas messages -- first the
    /// board-state broadcast, then one object-commit broadcast per object
    /// in page-major, z-order. The SFU chunks this stream at
    /// `MAX_SNAPSHOT_CHUNK_BYTES`.
    ///
    /// Bounded rule (the brief's open question): snapshots are
    /// all-or-nothing. The frames are encoded and accumulated one at a time,
    /// and the builder refuses (returning the bytes it would have needed) as
    /// soon as the stream passes the chunk cap -- so an over-cap board costs
    /// one chunk's worth of work, never the full encode. The SFU then logs a
    /// WARN and sends no chunks: a partial snapshot would let a joiner
    /// reconstruct a silently truncated board, which is worse than none. The
    /// joiner still got the standalone `BoardStateBroadcast` and can resync
    /// after page changes; the cap is 2 MiB framed, far past any realistic
    /// board.
    pub fn build_snapshot_stream(&self) -> Result<Vec<u8>, usize> {
        self.build_snapshot_stream_with_cap(MAX_SNAPSHOT_CHUNKS as usize * MAX_SNAPSHOT_CHUNK_BYTES)
    }

    /// [`Self::build_snapshot_stream`] with an explicit framed-byte budget:
    /// the cap is a parameter so a test can prove the early abort with a few
    /// objects instead of a multi-megabyte board.
    pub fn build_snapshot_stream_with_cap(&self, max_stream: usize) -> Result<Vec<u8>, usize> {
        let mut stream = Vec::new();
        append_snapshot_frame(&mut stream, &self.encode_state_broadcast(), max_stream)?;
        for (page_idx, objects) in self.pages.iter().enumerate() {
            let scope = CanvasScope::Whiteboard {
                page: page_idx as u8,
            };
            for (id, z, data) in objects {
                let frame = encode_object_commit_broadcast(
                    scope,
                    id.author,
                    id.local_seq,
                    *z,
                    self.revision,
                    data,
                );
                append_snapshot_frame(&mut stream, &frame, max_stream)?;
            }
        }
        Ok(stream)
    }
}

/// Append one `u16`-length-prefixed frame, refusing (with the byte count it
/// would have needed) as soon as the stream would pass `max_stream`. Frames
/// are encoded by the caller one at a time, so an over-cap board aborts
/// early instead of encoding every object first. Shared with the screen
/// annotation module, whose snapshots have the same framing and cap.
pub(crate) fn append_snapshot_frame(
    stream: &mut Vec<u8>,
    frame: &[u8],
    max_stream: usize,
) -> Result<(), usize> {
    if frame.len() > usize::from(u16::MAX) {
        return Err(usize::MAX);
    }
    let needed = stream.len().saturating_add(frame.len() + 2);
    if needed > max_stream {
        return Err(needed);
    }
    stream.extend_from_slice(&(frame.len() as u16).to_le_bytes());
    stream.extend_from_slice(frame);
    Ok(())
}

fn whiteboard_page(scope: CanvasScope) -> Result<u8, WbReject> {
    match scope {
        CanvasScope::Whiteboard { page } => Ok(page),
        CanvasScope::ScreenAnnotation { .. } => Err(WbReject::ScreenScope),
    }
}

/// One sender's whiteboard token buckets plus its laser sequence.
///
/// One entry per participant label in the SFU, created on first use and
/// evicted when the label's last leg is reaped (with the reaction
/// limiters), so a 30 h run holds one small entry per *live* participant,
/// never per departed one.
///
/// Rates are the brief's: realtime (laser move, stroke delta) 60/s burst 15;
/// reliable (commit, erase, clear, board control) 20/s burst 10; resync
/// 1 per 2 s burst 1 per domain (whiteboard, screen annotation and file
/// offers have a bucket each, so re-requesting one stream never spends
/// another's token).
/// Refusal spends nothing (hammering digs no deeper
/// hole), and a backwards `now` earns nothing and moves nothing, the same
/// monotonic discipline as `ReactionRateLimiter`.
#[derive(Clone, Debug)]
pub struct WbPeerLimiters {
    rt: TokenBucket,
    rel: TokenBucket,
    /// Resync requests for the whiteboard snapshot stream (domain 1).
    resync_wb: TokenBucket,
    /// Resync requests for the screen-annotation snapshot stream (domain
    /// 2). Kept apart from the whiteboard's: a client whose canvas streams
    /// fail re-requests both, and one shared token would silently drop the
    /// second.
    resync_ann: TokenBucket,
    /// Resync requests for the file-offer list (domain 3): a re-request of
    /// the room's offers must not spend the canvas streams' tokens either.
    resync_files: TokenBucket,
    /// Late-joiner snapshots, charged apart from explicit resyncs so a
    /// join's automatic snapshot never spends the client's one resync
    /// token (and a join loop still cannot amplify snapshot work).
    snapshot: TokenBucket,
    /// SFU per-sender laser sequence stamped into laser broadcasts.
    pub laser_seq: u32,
    /// When the sampled "canvas laser relayed" DEBUG line last fired for this
    /// peer, in milliseconds since SFU start; `0` = never. See
    /// [`Self::allow_laser_log`].
    pub laser_logged_ms: u64,
}

impl Default for WbPeerLimiters {
    fn default() -> Self {
        Self::new()
    }
}

impl WbPeerLimiters {
    pub fn new() -> Self {
        Self {
            // 60 tokens/s, burst 15.
            rt: TokenBucket::new(15, 60_000),
            // 20 tokens/s, burst 10.
            rel: TokenBucket::new(10, 20_000),
            // 1 token per 2 s (500 milli-tokens/s), burst 1, per domain.
            resync_wb: TokenBucket::new(1, 500),
            resync_ann: TokenBucket::new(1, 500),
            resync_files: TokenBucket::new(1, 500),
            snapshot: TokenBucket::new(1, 500),
            laser_seq: 0,
            laser_logged_ms: 0,
        }
    }

    /// Realtime ops (laser move, stroke delta) at `now`.
    pub fn allow_rt(&mut self, now: Instant) -> bool {
        self.rt.allow(now)
    }

    /// Reliable ops (commit, erase, clear, board control) at `now`.
    pub fn allow_rel(&mut self, now: Instant) -> bool {
        self.rel.allow(now)
    }

    /// Snapshot resync requests for `domain` at `now`: one per 2 s, per
    /// domain. The whiteboard, the screen-annotation stream and the file
    /// offers are separate snapshots a client may need independently (a
    /// failed stream is re-requested per domain), so a shared token would
    /// silently drop the second request.
    pub fn allow_resync(&mut self, domain: u8, now: Instant) -> bool {
        match domain {
            RESYNC_DOMAIN_SCREEN_ANNOTATION => self.resync_ann.allow(now),
            RESYNC_DOMAIN_FILES => self.resync_files.allow(now),
            // Decode accepts only the three domains; anything else is charged
            // to the whiteboard bucket so the signature stays total.
            _ => self.resync_wb.allow(now),
        }
    }

    /// Late-joiner snapshots at `now`: one per 2 s, apart from resyncs.
    pub fn allow_snapshot(&mut self, now: Instant) -> bool {
        self.snapshot.allow(now)
    }

    pub fn next_laser_seq(&mut self) -> u32 {
        self.laser_seq = self.laser_seq.wrapping_add(1);
        self.laser_seq
    }

    /// Whether the sampled "canvas laser relayed" DEBUG line may be emitted
    /// at `now_ms` (milliseconds since SFU start): at most one per 2 s per
    /// peer, so a laser streaming at 60 Hz cannot flood the log.
    /// `laser_logged_ms` starts at `0` meaning "never logged", so the first
    /// relay logs at once; the stamp is kept non-zero so that sentinel is
    /// not re-armed (the window is then at least 2 s, never shorter).
    pub fn allow_laser_log(&mut self, now_ms: u64) -> bool {
        if self.laser_logged_ms != 0 && now_ms.saturating_sub(self.laser_logged_ms) < 2_000 {
            return false;
        }
        self.laser_logged_ms = now_ms.max(1);
        true
    }
}

/// Integer token bucket in milli-tokens (1000 per token), refilled from a
/// monotonic `Instant` stamp the caller injects -- never a wall clock read
/// here. `rate_milli_per_sec` is the refill: earning is
/// `elapsed_ms * rate / 1000` milli-tokens, saturating at the burst.
#[derive(Clone, Debug)]
struct TokenBucket {
    capacity_milli: u64,
    rate_milli_per_sec: u64,
    tokens_milli: u64,
    /// Sub-milli-token earning remainder carried between refills, so a
    /// 2 s-per-token rate (0.5 milli-tokens/ms) accrues exactly instead
    /// of rounding down on every frequent call.
    earn_carry: u64,
    last: Option<Instant>,
}

impl TokenBucket {
    fn new(burst: u64, rate_milli_per_sec: u64) -> Self {
        Self {
            capacity_milli: burst * 1_000,
            rate_milli_per_sec,
            tokens_milli: burst * 1_000,
            earn_carry: 0,
            last: None,
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        match self.last {
            None => self.last = Some(now),
            Some(last) => {
                let elapsed_ms = now.saturating_duration_since(last).as_millis() as u64;
                if elapsed_ms > 0 {
                    let total = elapsed_ms
                        .saturating_mul(self.rate_milli_per_sec)
                        .saturating_add(self.earn_carry);
                    let earned = total / 1_000;
                    self.earn_carry = total % 1_000;
                    self.tokens_milli = self
                        .tokens_milli
                        .saturating_add(earned)
                        .min(self.capacity_milli);
                    // Saturating Instant + Duration: only ever move forwards.
                    self.last = Some(last.max(now));
                }
            }
        }
        if self.tokens_milli >= 1_000 {
            self.tokens_milli -= 1_000;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_proto::canvas::{
        CanvasMsg, NormPoint, RESYNC_DOMAIN_WHITEBOARD, StrokeStyle, ToolKind, decode,
    };
    use openroom_proto::datachannel::DataChannelKind;

    fn wb(page: u8) -> CanvasScope {
        CanvasScope::Whiteboard { page }
    }

    fn rect() -> CanvasObjectData {
        CanvasObjectData::Rect {
            style: StrokeStyle {
                color_rgba: 0x1122_3344,
                width_bp: 100,
            },
            min: NormPoint { x: 10, y: 20 },
            max: NormPoint { x: 30, y: 40 },
        }
    }

    fn pen(points: u16) -> CanvasObjectData {
        CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: StrokeStyle {
                color_rgba: 0xff00_00ff,
                width_bp: 200,
            },
            points: (0..points).map(|i| NormPoint { x: i, y: i }).collect(),
        }
    }

    #[test]
    fn open_close_are_noops_when_already_there_and_owner_is_stamped() {
        let mut b = WhiteboardRoomState::new();
        assert_eq!(b.apply_close(7), Ok(WbOutcome::NoOp));
        assert_eq!(b.revision, 0);
        assert_eq!(b.apply_open(7, false), Ok(WbOutcome::Changed(1)));
        assert!(b.open);
        assert_eq!(b.owner_id, 7);
        assert_eq!(b.apply_open(9, false), Ok(WbOutcome::NoOp));
        assert_eq!(b.revision, 1);
        assert_eq!(b.apply_close(9), Err(WbReject::PermissionDenied));
        assert!(b.open);
        assert_eq!(b.apply_close(7), Ok(WbOutcome::Changed(2)));
        assert!(!b.open);
        assert_eq!(b.apply_open(9, false), Err(WbReject::PermissionDenied));
        assert_eq!(b.apply_open(7, false), Ok(WbOutcome::Changed(3)));
        assert_eq!(b.owner_id, 7);
    }

    #[test]
    fn pages_cap_at_ten_and_select_is_range_checked() {
        let mut b = WhiteboardRoomState::new();
        b.apply_open(1, false).expect("open");
        assert_eq!(b.page_count, 1);
        for _ in 1..MAX_WHITEBOARD_PAGES {
            assert!(b.apply_add_page(1).is_ok());
        }
        assert_eq!(b.page_count, MAX_WHITEBOARD_PAGES);
        assert_eq!(b.pages.len(), usize::from(MAX_WHITEBOARD_PAGES));
        assert_eq!(b.apply_add_page(1), Err(WbReject::PageLimit));
        assert_eq!(b.apply_select_page(1, 10), Err(WbReject::BadPage));
        assert!(b.apply_select_page(1, 9).is_ok());
        assert_eq!(b.active_page, 9);
    }

    #[test]
    fn draw_permission_follows_allow_flag_and_owner() {
        let mut b = WhiteboardRoomState::new();
        assert!(b.apply_open(100, false).is_ok());
        assert!(b.commit(200, wb(0), 1, rect()).is_ok());
        assert!(b.apply_set_allow(200, false).is_err());
        assert!(b.apply_set_allow(100, false).is_ok());
        assert_eq!(
            b.commit(200, wb(0), 2, rect()),
            Err(WbReject::PermissionDenied)
        );
        assert_eq!(
            b.erase(
                200,
                wb(0),
                ObjectId {
                    author: 200,
                    local_seq: 1
                }
            ),
            Err(WbReject::PermissionDenied)
        );
        assert_eq!(
            b.clear(200, wb(0), ClearMode::ClearPage),
            Err(WbReject::PermissionDenied)
        );
        assert_eq!(b.apply_add_page(200), Err(WbReject::PermissionDenied));
        assert!(b.commit(100, wb(0), 3, rect()).is_ok());
        assert!(b.on_owner_gone());
        assert_eq!(b.owner_id, 0);
        assert!(b.commit(200, wb(0), 4, rect()).is_ok());
        assert!(b.apply_set_allow(200, true).is_ok());
    }

    #[test]
    fn commit_assigns_monotonic_z_and_index_tracks_pages() {
        let mut b = WhiteboardRoomState::new();
        b.apply_open(1, false).expect("open");
        let (z0, _) = b.commit(1, wb(0), 10, rect()).expect("commit 0");
        let (z1, _) = b.commit(2, wb(0), 20, pen(3)).expect("commit 1");
        let (z2, _) = b.commit(1, wb(0), 11, rect()).expect("commit 2");
        assert!(z0 < z1 && z1 < z2, "z-order must be monotonic");
        assert_eq!(
            b.commit(1, wb(0), 10, rect()),
            Err(WbReject::DuplicateObject)
        );
        b.erase(
            2,
            wb(0),
            ObjectId {
                author: 2,
                local_seq: 20,
            },
        )
        .expect("erase middle");
        assert_eq!(b.total_objects(), 2);
        assert_eq!(
            b.index.get(&ObjectId {
                author: 1,
                local_seq: 11
            }),
            Some(&(0, 1))
        );
        let rev = b.revision;
        assert_eq!(
            b.erase(
                1,
                wb(0),
                ObjectId {
                    author: 2,
                    local_seq: 20
                }
            ),
            Err(WbReject::ObjectNotFound)
        );
        assert_eq!(
            b.erase(
                1,
                wb(1),
                ObjectId {
                    author: 1,
                    local_seq: 11
                }
            ),
            Err(WbReject::ObjectNotFound)
        );
        assert_eq!(b.revision, rev);
        assert_eq!(b.commit(1, wb(5), 99, rect()), Err(WbReject::BadPage));
        assert_eq!(
            b.commit(
                1,
                CanvasScope::ScreenAnnotation { share_session: 7 },
                1,
                rect()
            ),
            Err(WbReject::ScreenScope)
        );
    }

    #[test]
    fn clear_mine_removes_only_the_actors_objects() {
        let mut b = WhiteboardRoomState::new();
        b.apply_open(1, false).expect("open");
        b.commit(1, wb(0), 1, rect()).expect("a1");
        b.commit(2, wb(0), 1, rect()).expect("b1");
        b.commit(1, wb(0), 2, rect()).expect("a2");
        let (rev, removed) = b.clear(1, wb(0), ClearMode::ClearMine).expect("clear mine");
        assert_eq!(removed, 2);
        assert_eq!(b.revision, rev);
        assert_eq!(b.total_objects(), 1);
        assert_eq!(
            b.index.get(&ObjectId {
                author: 2,
                local_seq: 1
            }),
            Some(&(0, 0))
        );
        let (rev2, removed2) = b
            .clear(1, wb(0), ClearMode::ClearMine)
            .expect("clear again");
        assert_eq!((removed2, rev2), (0, rev));
        let (_, removed3) = b.clear(2, wb(0), ClearMode::ClearPage).expect("clear page");
        assert_eq!(removed3, 1);
        assert_eq!(b.total_objects(), 0);
        assert!(b.index.is_empty());
    }

    #[test]
    fn page_cap_refuses_the_2001st_object() {
        let mut b = WhiteboardRoomState::new();
        b.apply_open(1, false).expect("open");
        for seq in 0..MAX_OBJECTS_PER_PAGE as u32 {
            b.commit(1, wb(0), seq, rect()).expect("under the cap");
        }
        assert_eq!(b.page_object_count(0), MAX_OBJECTS_PER_PAGE);
        assert_eq!(b.commit(1, wb(0), 9999, rect()), Err(WbReject::PageFull));
        assert_eq!(b.page_object_count(0), MAX_OBJECTS_PER_PAGE);
    }

    #[test]
    fn stage_arbiter_refuses_open_over_screen_and_closes_on_screen() {
        let mut b = WhiteboardRoomState::new();
        assert_eq!(b.apply_open(1, true), Err(WbReject::ScreenActive));
        assert!(!b.open);
        assert_eq!(b.revision, 0);
        assert!(b.apply_open(1, false).is_ok());
        b.commit(1, wb(0), 1, rect()).expect("draw");
        let rev = b.revision;
        assert!(b.on_screen_authorized());
        assert!(!b.open);
        assert_eq!(b.revision, rev + 1);
        assert_eq!(b.total_objects(), 1);
        assert!(!b.on_screen_authorized());
        assert_eq!(b.revision, rev + 1);
    }

    #[test]
    fn snapshot_stream_frames_state_then_objects_in_z_order() {
        let mut b = WhiteboardRoomState::new();
        b.apply_open(42, false).expect("open");
        b.apply_add_page(42).expect("page 2");
        b.commit(42, wb(0), 1, pen(2)).expect("p0");
        b.commit(7, wb(1), 5, rect()).expect("p1");
        b.apply_select_page(42, 1).expect("select");
        let stream = b.build_snapshot_stream().expect("snapshot fits");
        let mut frames = Vec::new();
        let mut pos = 0usize;
        while pos < stream.len() {
            let len = u16::from_le_bytes([stream[pos], stream[pos + 1]]) as usize;
            pos += 2;
            frames.push(
                decode(DataChannelKind::Reliable, &stream[pos..pos + len]).expect("frame decodes"),
            );
            pos += len;
        }
        assert_eq!(pos, stream.len());
        assert_eq!(frames.len(), 3);
        assert_eq!(
            frames[0],
            CanvasMsg::BoardStateBroadcast {
                open: true,
                active_page: 1,
                page_count: 2,
                owner_id: 42,
                allow_participants_draw: true,
                revision: b.revision,
            }
        );
        assert!(matches!(
            (&frames[1], &frames[2]),
            (
                CanvasMsg::ObjectCommitBroadcast {
                    scope: CanvasScope::Whiteboard { page: 0 },
                    author: 42,
                    local_seq: 1,
                    ..
                },
                CanvasMsg::ObjectCommitBroadcast {
                    scope: CanvasScope::Whiteboard { page: 1 },
                    author: 7,
                    local_seq: 5,
                    ..
                },
            )
        ));
    }

    #[test]
    fn snapshot_over_the_chunk_cap_is_refused_wholesale() {
        let mut b = WhiteboardRoomState::new();
        b.apply_open(1, false).expect("open");
        for seq in 0..1_100u32 {
            b.commit(1, wb(0), seq, pen(512))
                .expect("under the page cap");
        }
        let needed = b.build_snapshot_stream().expect_err("over the cap");
        assert!(needed > MAX_SNAPSHOT_CHUNKS as usize * MAX_SNAPSHOT_CHUNK_BYTES);
    }

    #[test]
    fn token_buckets_match_the_brief_rates() {
        let t0 = Instant::now();
        let mut l = WbPeerLimiters::new();
        for _ in 0..15 {
            assert!(l.allow_rt(t0));
        }
        assert!(!l.allow_rt(t0));
        let t1 = t0 + std::time::Duration::from_secs(1);
        for _ in 0..15 {
            assert!(l.allow_rt(t1));
        }
        assert!(!l.allow_rt(t1));
        for _ in 0..10 {
            assert!(l.allow_rel(t0));
        }
        assert!(!l.allow_rel(t0));
        let t2 = t0 + std::time::Duration::from_millis(500);
        assert!(l.allow_rel(t2));
        assert!(l.allow_resync(RESYNC_DOMAIN_WHITEBOARD, t0));
        assert!(!l.allow_resync(RESYNC_DOMAIN_WHITEBOARD, t0));
        assert!(!l.allow_resync(
            RESYNC_DOMAIN_WHITEBOARD,
            t0 + std::time::Duration::from_millis(1_999)
        ));
        assert!(l.allow_resync(
            RESYNC_DOMAIN_WHITEBOARD,
            t0 + std::time::Duration::from_millis(2_000)
        ));
        let mut l2 = WbPeerLimiters::new();
        for _ in 0..15 {
            assert!(l2.allow_rt(t1));
        }
        assert!(!l2.allow_rt(t0));
    }

    #[test]
    fn resync_buckets_are_independent_per_domain() {
        let t0 = Instant::now();
        let mut l = WbPeerLimiters::new();
        // Drain the whiteboard bucket: the annotation stream still has its
        // own token, so a client re-requesting both gets both snapshots.
        assert!(l.allow_resync(RESYNC_DOMAIN_WHITEBOARD, t0));
        assert!(!l.allow_resync(RESYNC_DOMAIN_WHITEBOARD, t0));
        assert!(l.allow_resync(RESYNC_DOMAIN_SCREEN_ANNOTATION, t0));
        assert!(!l.allow_resync(RESYNC_DOMAIN_SCREEN_ANNOTATION, t0));
        // Each refills on its own clock after 2 s.
        let t1 = t0 + std::time::Duration::from_secs(2);
        assert!(l.allow_resync(RESYNC_DOMAIN_WHITEBOARD, t1));
        assert!(l.allow_resync(RESYNC_DOMAIN_SCREEN_ANNOTATION, t1));

        // The other order: draining the annotation bucket leaves the
        // whiteboard's token untouched.
        let mut l2 = WbPeerLimiters::new();
        assert!(l2.allow_resync(RESYNC_DOMAIN_SCREEN_ANNOTATION, t0));
        assert!(!l2.allow_resync(RESYNC_DOMAIN_SCREEN_ANNOTATION, t0));
        assert!(l2.allow_resync(RESYNC_DOMAIN_WHITEBOARD, t0));
    }

    #[test]
    fn file_resync_bucket_is_independent_of_the_canvas_domains() {
        let t0 = Instant::now();
        let mut l = WbPeerLimiters::new();
        // One token per domain: draining the file bucket leaves the two
        // canvas streams theirs, and vice versa.
        assert!(l.allow_resync(RESYNC_DOMAIN_FILES, t0));
        assert!(!l.allow_resync(RESYNC_DOMAIN_FILES, t0));
        assert!(l.allow_resync(RESYNC_DOMAIN_WHITEBOARD, t0));
        assert!(l.allow_resync(RESYNC_DOMAIN_SCREEN_ANNOTATION, t0));
        // The file bucket refills on its own 2 s clock.
        assert!(!l.allow_resync(
            RESYNC_DOMAIN_FILES,
            t0 + std::time::Duration::from_millis(1_999)
        ));
        assert!(l.allow_resync(
            RESYNC_DOMAIN_FILES,
            t0 + std::time::Duration::from_millis(2_000)
        ));
    }

    #[test]
    fn laser_sequence_is_per_sender_and_monotonic() {
        let mut l = WbPeerLimiters::new();
        assert_eq!(l.next_laser_seq(), 1);
        assert_eq!(l.next_laser_seq(), 2);
    }

    #[test]
    fn laser_log_samples_at_most_once_per_two_seconds() {
        let mut l = WbPeerLimiters::new();
        assert!(l.allow_laser_log(0), "the first relay logs at once");
        assert!(!l.allow_laser_log(1_000));
        assert!(l.allow_laser_log(2_001));
        assert!(!l.allow_laser_log(3_000));
        assert!(l.allow_laser_log(4_002));
    }

    #[test]
    fn clear_viewers_is_refused_on_a_whiteboard_scope() {
        let mut b = WhiteboardRoomState::new();
        b.apply_open(1, false).expect("open");
        b.commit(1, wb(0), 1, rect()).expect("own");
        b.commit(2, wb(0), 1, rect()).expect("other");
        assert_eq!(
            b.clear(1, wb(0), ClearMode::ClearViewers),
            Err(WbReject::PermissionDenied)
        );
        assert_eq!(b.total_objects(), 2, "a refused clear removed nothing");
    }

    #[test]
    fn closed_board_refuses_sticky_ops() {
        let mut b = WhiteboardRoomState::new();
        assert_eq!(b.commit(1, wb(0), 1, rect()), Err(WbReject::BoardClosed));
        assert_eq!(b.apply_add_page(1), Err(WbReject::BoardClosed));
        assert_eq!(b.apply_select_page(1, 0), Err(WbReject::BoardClosed));
        assert_eq!(
            b.clear(1, wb(0), ClearMode::ClearPage),
            Err(WbReject::BoardClosed)
        );
        b.apply_open(1, false).expect("open");
        b.commit(1, wb(0), 1, rect()).expect("commit");
        b.apply_close(1).expect("close");
        assert_eq!(b.commit(1, wb(0), 2, rect()), Err(WbReject::BoardClosed));
        assert_eq!(
            b.erase(
                1,
                wb(0),
                ObjectId {
                    author: 1,
                    local_seq: 1,
                },
            ),
            Err(WbReject::BoardClosed)
        );
        assert_eq!(b.total_objects(), 1, "a closed board keeps its pages");
    }

    #[test]
    fn snapshot_builder_aborts_past_the_cap_early() {
        let mut b = WhiteboardRoomState::new();
        b.apply_open(1, false).expect("open");
        b.commit(1, wb(0), 1, rect()).expect("a");
        b.commit(1, wb(0), 2, rect()).expect("b");
        let full = b.build_snapshot_stream().expect("fits");
        // One byte under the full size: refused, naming the size it needs.
        assert_eq!(
            b.build_snapshot_stream_with_cap(full.len() - 1),
            Err(full.len())
        );
        assert_eq!(b.build_snapshot_stream_with_cap(full.len()), Ok(full));
    }
}
