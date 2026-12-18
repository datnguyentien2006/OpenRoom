//! Per-room authoritative screen-annotation state for the SFU (Phase 2).
//!
//! This is the sticky state behind the [`CanvasScope::ScreenAnnotation`]
//! wire scope in `openroom_proto::canvas`, the counterpart of
//! [`crate::whiteboard`] for the screen share. The SFU (`crate::sfu`) owns
//! one [`AnnotationRoomState`] per room, keyed by the room id exactly like
//! the boards, and applies every accepted client op here before fanning out
//! the SFU-stamped broadcast. Authorship is never taken from a payload: the
//! caller passes the actor id the SFU derived from the sender's
//! authenticated participant label (`sender_id_for_participant`), and that
//! is the author stored on every object and stamped into every broadcast.
//!
//! One share at a time per room, identified by a monotonic non-zero
//! `share_session` ([`AnnotationRoomState::start_share`]). Every op
//! names the session it was drawn for; an op naming any other session --
//! or arriving while no share is active -- is [`AnnReject::StaleSession`]
//! and mutates nothing. Session `0` is reserved for "no share" and is
//! never minted (the mint wraps past it).
//!
//! Permission matrix:
//!
//! * presenter or host: draw, laser, erase any object, ClearMine,
//!   ClearViewers, ClearAll, and set whether viewers may annotate;
//! * viewer with `allow_viewers_annotate` off (the default): every op is
//!   refused;
//! * viewer with it on: draw, laser, ClearMine, and erase only its own
//!   objects -- never ClearViewers/ClearAll, never another author's
//!   object.
//!
//! Host determination: the SFU has no host notion of its own (the room
//! roster lives in `openroom-app`), exactly as the whiteboard documents.
//! `host_id` is supplied by the caller and `0` means "no host known"; the
//! presenter -- the label the room authorized for the screen share -- is
//! then the only authority. The room never hands the SFU a host id today,
//! so the SFU passes `0`.
//!
//! Bounds mirror the whiteboard so a hostile or broken peer cannot grow
//! memory without limit: at most `MAX_OBJECTS_PER_PAGE` (2000) committed
//! objects per share (an annotation layer is one page), with an object
//! lookup index kept beside the z-ordered vector, and all-or-nothing
//! snapshots capped at `MAX_SNAPSHOT_CHUNKS * MAX_SNAPSHOT_CHUNK_BYTES`
//! framed bytes (see [`AnnotationRoomState::build_snapshot_stream`]).
//!
//! Stage relationship: a screen share and a whiteboard never coexist in one
//! room -- the whiteboard module's stage arbiter closes the board when a
//! screen is authorized -- so annotation objects live on the screen stage,
//! and stopping the share clears them.

use std::collections::HashMap;

use openroom_proto::canvas::{
    CanvasObjectData, CanvasScope, ClearMode, MAX_OBJECTS_PER_PAGE, MAX_SNAPSHOT_CHUNK_BYTES,
    MAX_SNAPSHOT_CHUNKS, ObjectId, encode_annotation_control, encode_annotation_state_broadcast,
    encode_board_clear_broadcast, encode_object_commit_broadcast, encode_object_erase_broadcast,
};

use crate::whiteboard::append_snapshot_frame;

/// Why an annotation op was refused. The SFU maps each variant to a DEBUG
/// line and a counter; none of them disconnects the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnReject {
    /// The named share session is not the room's current, active one
    /// (never started, already stopped, or superseded by a newer share).
    StaleSession,
    /// The actor may not do this: a viewer with annotation off, a viewer
    /// erasing another author's object, or a viewer clearing the layer.
    PermissionDenied,
    /// Malformed for this state: a duplicate object id, an erase of an
    /// object that is not on the layer, or a whiteboard scope handed to
    /// the annotation engine.
    Invalid,
    /// A commit past `MAX_OBJECTS_PER_PAGE`.
    TooManyObjects,
}

/// The authoritative annotation layer of one room.
#[derive(Clone, Debug)]
pub struct AnnotationRoomState {
    pub active: bool,
    /// Non-zero while active; `0` when no share is running.
    pub share_session: u32,
    /// The presenter's participant label, empty while inactive.
    pub presenter_label: String,
    /// FNV-1a64 of `presenter_label`, `0` while inactive.
    pub presenter_id: u64,
    /// The room's host id when the caller knows it; `0` = unknown (the
    /// media plane has no roster). Only consulted while active.
    pub host_id: u64,
    /// Viewers may draw/erase-their-own while set. Off at every share
    /// start; only the presenter or host may turn it on.
    pub allow_viewers_annotate: bool,
    /// Monotonic; bumped on every accepted change.
    pub revision: u64,
    /// Next z-order handed to a committed object, wrapping `u32`.
    pub next_z_order: u32,
    /// Committed objects in z-order: `(ObjectId, z, data)`.
    pub objects: Vec<(ObjectId, u32, CanvasObjectData)>,
    /// ObjectId -> position in `objects`. Maintained beside it on every
    /// commit/erase/clear so lookup is O(1) and the vector stays in
    /// z-order for snapshot replay.
    index: HashMap<ObjectId, usize>,
    /// Last minted share session; persists across stops so a restarted
    /// share never reuses a session a stale client op could still name.
    next_session: u32,
}

impl Default for AnnotationRoomState {
    fn default() -> Self {
        Self::new()
    }
}

impl AnnotationRoomState {
    pub fn new() -> Self {
        Self {
            active: false,
            share_session: 0,
            presenter_label: String::new(),
            presenter_id: 0,
            host_id: 0,
            allow_viewers_annotate: false,
            revision: 0,
            next_z_order: 0,
            objects: Vec::new(),
            index: HashMap::new(),
            next_session: 0,
        }
    }

    /// Whether a late joiner needs the layer: a share is running.
    pub fn has_snapshot_content(&self) -> bool {
        self.active
    }

    pub fn total_objects(&self) -> usize {
        self.objects.len()
    }

    /// The next non-zero session: `wrapping_add` then skip `0`, so the
    /// reserved "no share" value is never minted even after `u32::MAX`.
    fn mint_session(&mut self) -> u32 {
        loop {
            self.next_session = self.next_session.wrapping_add(1);
            if self.next_session != 0 {
                return self.next_session;
            }
        }
    }

    /// Begin a share for `presenter_label`/`presenter_id`, headed by
    /// `host_id` (`0` = unknown). Mints a fresh session, starts from an
    /// empty, view-only layer (objects of a previous share never leak into
    /// this one), bumps the revision, and returns the session plus the
    /// encoded `AnnotationStateBroadcast` to fan out.
    pub fn start_share(
        &mut self,
        presenter_label: &str,
        presenter_id: u64,
        host_id: u64,
    ) -> (u32, Vec<u8>) {
        self.active = true;
        self.share_session = self.mint_session();
        self.presenter_label = presenter_label.to_string();
        self.presenter_id = presenter_id;
        self.host_id = host_id;
        self.allow_viewers_annotate = false;
        self.objects.clear();
        self.index.clear();
        self.next_z_order = 0;
        self.revision = self.revision.wrapping_add(1);
        (self.share_session, self.state_broadcast_bytes())
    }

    /// End the share: inactive, session `0`, no presenter, objects cleared,
    /// revision bumped before the broadcast is composed, and the encoded
    /// `AnnotationStateBroadcast` returned for fan-out.
    pub fn stop_share(&mut self) -> Vec<u8> {
        self.active = false;
        self.share_session = 0;
        self.presenter_id = 0;
        self.presenter_label.clear();
        self.allow_viewers_annotate = false;
        self.objects.clear();
        self.index.clear();
        self.next_z_order = 0;
        self.revision = self.revision.wrapping_add(1);
        self.state_broadcast_bytes()
    }

    /// Whether `sender_id`/`label` is the current share's presenter. The id
    /// is the primary fact (the SFU derives it from the authenticated
    /// label); the label comparison is a fallback so a hash collision can
    /// never silently demote the presenter.
    pub fn is_presenter(&self, sender_id: u64, label: &str) -> bool {
        self.active && (sender_id == self.presenter_id || label == self.presenter_label)
    }

    /// Whether `sender_id` is the room host, when the caller knew one.
    pub fn is_host(&self, sender_id: u64) -> bool {
        self.active && self.host_id != 0 && sender_id == self.host_id
    }

    fn is_manager(&self, sender_id: u64, label: &str) -> bool {
        self.is_presenter(sender_id, label) || self.is_host(sender_id)
    }

    /// The session gate every op passes first: the scope must name the
    /// current active share. A whiteboard scope is a dispatch error, not a
    /// stale session.
    fn check_scope(&self, scope: CanvasScope) -> Result<(), AnnReject> {
        match scope {
            CanvasScope::ScreenAnnotation { share_session } => {
                if !self.active || share_session != self.share_session {
                    Err(AnnReject::StaleSession)
                } else {
                    Ok(())
                }
            }
            CanvasScope::Whiteboard { .. } => Err(AnnReject::Invalid),
        }
    }

    /// Live drawing rights: presenter/host always, a viewer only while the
    /// presenter has allowed viewer annotation.
    fn check_live_permission(&self, sender_id: u64, label: &str) -> Result<(), AnnReject> {
        if self.is_manager(sender_id, label) || self.allow_viewers_annotate {
            Ok(())
        } else {
            Err(AnnReject::PermissionDenied)
        }
    }

    /// The laser permission decision (the SFU composes the broadcast: it
    /// owns the per-sender laser sequence).
    pub fn check_laser(
        &self,
        sender_id: u64,
        label: &str,
        scope: CanvasScope,
    ) -> Result<(), AnnReject> {
        self.check_scope(scope)?;
        self.check_live_permission(sender_id, label)
    }

    /// The in-flight stroke-delta permission decision (same matrix as the
    /// laser; the SFU composes the broadcast).
    pub fn check_stroke(
        &self,
        sender_id: u64,
        label: &str,
        scope: CanvasScope,
    ) -> Result<(), AnnReject> {
        self.check_scope(scope)?;
        self.check_live_permission(sender_id, label)
    }

    /// Set whether viewers may annotate. Presenter or host only, active
    /// share only. Returns the encoded `AnnotationControl` broadcast.
    pub fn set_allow_viewers(
        &mut self,
        sender_id: u64,
        label: &str,
        allow: bool,
    ) -> Result<Vec<u8>, AnnReject> {
        if !self.active {
            return Err(AnnReject::StaleSession);
        }
        if !self.is_manager(sender_id, label) {
            return Err(AnnReject::PermissionDenied);
        }
        self.allow_viewers_annotate = allow;
        self.revision = self.revision.wrapping_add(1);
        Ok(encode_annotation_control(allow))
    }

    /// Commit one object authored by `sender_id` (SFU-stamped, never from
    /// the payload) to the share. Returns the encoded
    /// `ObjectCommitBroadcast`.
    pub fn commit(
        &mut self,
        sender_id: u64,
        label: &str,
        scope: CanvasScope,
        local_seq: u32,
        data: CanvasObjectData,
    ) -> Result<Vec<u8>, AnnReject> {
        self.check_scope(scope)?;
        self.check_live_permission(sender_id, label)?;
        let id = ObjectId {
            author: sender_id,
            local_seq,
        };
        if self.index.contains_key(&id) {
            return Err(AnnReject::Invalid);
        }
        if self.objects.len() >= MAX_OBJECTS_PER_PAGE {
            return Err(AnnReject::TooManyObjects);
        }
        let z = self.next_z_order;
        self.next_z_order = self.next_z_order.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        let bytes = encode_object_commit_broadcast(
            scope,
            sender_id,
            local_seq,
            u64::from(z),
            self.revision,
            &data,
        );
        self.objects.push((id, z, data));
        self.index.insert(id, self.objects.len() - 1);
        Ok(bytes)
    }

    /// Erase `target` (addressed by its author/seq, which is data, not
    /// authorship). Presenter/host may erase anything; an allowed viewer
    /// only its own objects. Returns the encoded `ObjectEraseBroadcast`.
    pub fn erase(
        &mut self,
        sender_id: u64,
        label: &str,
        scope: CanvasScope,
        target: ObjectId,
    ) -> Result<Vec<u8>, AnnReject> {
        self.check_scope(scope)?;
        if !self.is_manager(sender_id, label)
            && (!self.allow_viewers_annotate || target.author != sender_id)
        {
            return Err(AnnReject::PermissionDenied);
        }
        let Some(pos) = self.index.remove(&target) else {
            return Err(AnnReject::Invalid);
        };
        self.objects.remove(pos);
        for (i, (id, _, _)) in self.objects.iter().enumerate().skip(pos) {
            self.index.insert(*id, i);
        }
        self.revision = self.revision.wrapping_add(1);
        Ok(encode_object_erase_broadcast(
            scope,
            target.author,
            target.local_seq,
            self.revision,
        ))
    }

    /// Clear the layer. `ClearMine` removes the sender's objects (presenter/
    /// host, or an allowed viewer); `ClearViewers` removes everyone but the
    /// current presenter's; `ClearPage` is ClearAll on an annotation scope.
    /// The last two are presenter/host only. Returns `None` when nothing was
    /// removed (no broadcast), else the encoded `BoardClearBroadcast`.
    pub fn clear(
        &mut self,
        sender_id: u64,
        label: &str,
        scope: CanvasScope,
        mode: ClearMode,
    ) -> Result<Option<Vec<u8>>, AnnReject> {
        self.check_scope(scope)?;
        match mode {
            ClearMode::ClearMine => self.check_live_permission(sender_id, label)?,
            ClearMode::ClearViewers | ClearMode::ClearPage => {
                if !self.is_manager(sender_id, label) {
                    return Err(AnnReject::PermissionDenied);
                }
            }
        }
        let before = self.objects.len();
        match mode {
            ClearMode::ClearMine => self.objects.retain(|(id, _, _)| id.author != sender_id),
            ClearMode::ClearViewers => {
                let presenter = self.presenter_id;
                self.objects.retain(|(id, _, _)| id.author == presenter);
            }
            ClearMode::ClearPage => self.objects.clear(),
        }
        let removed = before - self.objects.len();
        if removed == 0 {
            return Ok(None);
        }
        self.index.clear();
        for (i, (id, _, _)) in self.objects.iter().enumerate() {
            self.index.insert(*id, i);
        }
        self.revision = self.revision.wrapping_add(1);
        Ok(Some(encode_board_clear_broadcast(
            scope,
            mode,
            sender_id,
            self.revision,
        )))
    }

    /// The wire state broadcast for this layer.
    pub fn state_broadcast_bytes(&self) -> Vec<u8> {
        encode_annotation_state_broadcast(
            self.active,
            self.share_session,
            self.presenter_id,
            self.allow_viewers_annotate,
            self.revision,
        )
    }

    /// The framed snapshot byte stream for a late joiner: `u16` LE
    /// length-prefixed complete canvas messages, first the annotation state
    /// broadcast, then one object-commit broadcast per object in z-order.
    /// The SFU chunks this at `MAX_SNAPSHOT_CHUNK_BYTES`.
    ///
    /// All-or-nothing, like the whiteboard: frames are encoded one at a time
    /// and the builder refuses (returning the byte count it would have
    /// needed) as soon as the stream passes the cap, so an over-cap layer
    /// costs one chunk's worth of work, never the full encode. A partial
    /// snapshot would let a joiner reconstruct a silently truncated layer.
    pub fn build_snapshot_stream(&self) -> Result<Vec<u8>, usize> {
        self.build_snapshot_stream_with_cap(MAX_SNAPSHOT_CHUNKS as usize * MAX_SNAPSHOT_CHUNK_BYTES)
    }

    /// [`Self::build_snapshot_stream`] with an explicit framed-byte budget,
    /// so a test can prove the early abort with a few objects.
    pub fn build_snapshot_stream_with_cap(&self, max_stream: usize) -> Result<Vec<u8>, usize> {
        let mut stream = Vec::new();
        append_snapshot_frame(&mut stream, &self.state_broadcast_bytes(), max_stream)?;
        let scope = CanvasScope::ScreenAnnotation {
            share_session: self.share_session,
        };
        for (id, z, data) in &self.objects {
            let frame = encode_object_commit_broadcast(
                scope,
                id.author,
                id.local_seq,
                u64::from(*z),
                self.revision,
                data,
            );
            append_snapshot_frame(&mut stream, &frame, max_stream)?;
        }
        Ok(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_proto::canvas::{CanvasMsg, NormPoint, StrokeStyle, decode};
    use openroom_proto::datachannel::DataChannelKind;

    const PRESENTER: u64 = 0x1111;
    const VIEWER: u64 = 0x2222;
    const HOST: u64 = 0x3333;

    fn sa(session: u32) -> CanvasScope {
        CanvasScope::ScreenAnnotation {
            share_session: session,
        }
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

    fn started() -> (AnnotationRoomState, u32) {
        let mut a = AnnotationRoomState::new();
        let (session, _) = a.start_share("presenter", PRESENTER, 0);
        (a, session)
    }

    #[test]
    fn start_share_mints_monotonic_nonzero_sessions_and_skips_zero_on_wrap() {
        let mut a = AnnotationRoomState::new();
        let (s1, bytes) = a.start_share("presenter", PRESENTER, 0);
        assert_eq!(s1, 1);
        assert!(a.active);
        assert_eq!(
            decode(DataChannelKind::Reliable, &bytes),
            Ok(CanvasMsg::AnnotationStateBroadcast {
                active: true,
                share_session: 1,
                presenter_id: PRESENTER,
                allow_viewers_annotate: false,
                revision: a.revision,
            })
        );
        let _ = a.stop_share();
        let (s2, _) = a.start_share("presenter", PRESENTER, 0);
        assert_eq!(s2, 2, "a restarted share must not reuse the last session");
        let _ = a.stop_share();
        // After u32::MAX the next mint wraps to 0, which is reserved: it is
        // skipped for 1. (That value repeats only after 2^32 shares.)
        a.next_session = u32::MAX;
        let (s3, _) = a.start_share("presenter", PRESENTER, 0);
        assert_ne!(s3, 0, "session 0 is reserved for no share");
        assert_eq!(s3, 1);
    }

    #[test]
    fn stale_or_inactive_session_is_rejected_by_every_op() {
        let (mut a, session) = started();
        let wrong = sa(session + 1);
        assert_eq!(
            a.check_laser(PRESENTER, "presenter", wrong),
            Err(AnnReject::StaleSession)
        );
        assert_eq!(
            a.check_stroke(PRESENTER, "presenter", wrong),
            Err(AnnReject::StaleSession)
        );
        assert_eq!(
            a.commit(PRESENTER, "presenter", wrong, 1, rect()),
            Err(AnnReject::StaleSession)
        );
        assert_eq!(
            a.erase(
                PRESENTER,
                "presenter",
                wrong,
                ObjectId {
                    author: PRESENTER,
                    local_seq: 1
                }
            ),
            Err(AnnReject::StaleSession)
        );
        assert_eq!(
            a.clear(PRESENTER, "presenter", wrong, ClearMode::ClearMine),
            Err(AnnReject::StaleSession)
        );

        let _ = a.stop_share();
        assert_eq!(
            a.check_laser(PRESENTER, "presenter", sa(session)),
            Err(AnnReject::StaleSession),
            "a stopped share's session is stale even for the presenter"
        );
        assert_eq!(
            a.commit(PRESENTER, "presenter", sa(session), 1, rect()),
            Err(AnnReject::StaleSession)
        );
        assert_eq!(
            a.set_allow_viewers(PRESENTER, "presenter", true),
            Err(AnnReject::StaleSession)
        );

        // A whiteboard scope is a dispatch error, never a live annotation op.
        let (a2, _) = started();
        assert_eq!(
            a2.check_laser(PRESENTER, "presenter", CanvasScope::Whiteboard { page: 0 }),
            Err(AnnReject::Invalid)
        );
    }

    #[test]
    fn viewers_are_rejected_while_allow_is_off_by_default() {
        let (mut a, session) = started();
        assert!(!a.allow_viewers_annotate, "viewer annotation defaults off");
        assert_eq!(
            a.check_laser(VIEWER, "viewer", sa(session)),
            Err(AnnReject::PermissionDenied)
        );
        assert_eq!(
            a.check_stroke(VIEWER, "viewer", sa(session)),
            Err(AnnReject::PermissionDenied)
        );
        assert_eq!(
            a.commit(VIEWER, "viewer", sa(session), 1, rect()),
            Err(AnnReject::PermissionDenied)
        );
        assert_eq!(
            a.erase(
                VIEWER,
                "viewer",
                sa(session),
                ObjectId {
                    author: VIEWER,
                    local_seq: 1
                }
            ),
            Err(AnnReject::PermissionDenied)
        );
        assert_eq!(
            a.clear(VIEWER, "viewer", sa(session), ClearMode::ClearMine),
            Err(AnnReject::PermissionDenied)
        );
        assert_eq!(
            a.set_allow_viewers(VIEWER, "viewer", true),
            Err(AnnReject::PermissionDenied),
            "a viewer may never grant itself annotation"
        );
    }

    #[test]
    fn allowed_viewer_draws_and_erases_only_own_objects() {
        let (mut a, session) = started();
        a.commit(PRESENTER, "presenter", sa(session), 1, rect())
            .expect("presenter draw");
        a.set_allow_viewers(PRESENTER, "presenter", true)
            .expect("presenter grants");

        assert!(a.check_laser(VIEWER, "viewer", sa(session)).is_ok());
        assert!(a.check_stroke(VIEWER, "viewer", sa(session)).is_ok());
        a.commit(VIEWER, "viewer", sa(session), 1, rect())
            .expect("viewer draw");

        // Another author's object is never a viewer's to erase...
        assert_eq!(
            a.erase(
                VIEWER,
                "viewer",
                sa(session),
                ObjectId {
                    author: PRESENTER,
                    local_seq: 1
                }
            ),
            Err(AnnReject::PermissionDenied)
        );
        // ...its own is.
        assert!(
            a.erase(
                VIEWER,
                "viewer",
                sa(session),
                ObjectId {
                    author: VIEWER,
                    local_seq: 1
                }
            )
            .is_ok()
        );
        // ClearViewers / ClearAll stay presenter-only even while allow is on.
        assert_eq!(
            a.clear(VIEWER, "viewer", sa(session), ClearMode::ClearViewers),
            Err(AnnReject::PermissionDenied)
        );
        assert_eq!(
            a.clear(VIEWER, "viewer", sa(session), ClearMode::ClearPage),
            Err(AnnReject::PermissionDenied)
        );
        // ClearMine is a viewer's own clear.
        a.commit(VIEWER, "viewer", sa(session), 2, rect())
            .expect("viewer draw 2");
        assert!(
            a.clear(VIEWER, "viewer", sa(session), ClearMode::ClearMine)
                .expect("clear mine")
                .is_some()
        );
    }

    #[test]
    fn clear_viewers_preserves_the_presenters_objects() {
        let (mut a, session) = started();
        a.commit(PRESENTER, "presenter", sa(session), 1, rect())
            .expect("p1");
        a.commit(PRESENTER, "presenter", sa(session), 2, rect())
            .expect("p2");
        a.set_allow_viewers(PRESENTER, "presenter", true)
            .expect("grant");
        a.commit(VIEWER, "viewer", sa(session), 1, rect())
            .expect("v1");

        let bytes = a
            .clear(PRESENTER, "presenter", sa(session), ClearMode::ClearViewers)
            .expect("clear viewers")
            .expect("broadcast");
        assert_eq!(a.objects.len(), 2);
        assert!(a.objects.iter().all(|(id, _, _)| id.author == PRESENTER));
        assert_eq!(a.index.len(), 2);
        assert_eq!(
            decode(DataChannelKind::Reliable, &bytes),
            Ok(CanvasMsg::BoardClearBroadcast {
                scope: sa(session),
                clear_mode: ClearMode::ClearViewers,
                actor_id: PRESENTER,
                revision: a.revision,
            })
        );
        // A second ClearViewers removes nothing: no revision bump, no message.
        let rev = a.revision;
        assert_eq!(
            a.clear(PRESENTER, "presenter", sa(session), ClearMode::ClearViewers),
            Ok(None)
        );
        assert_eq!(a.revision, rev);
    }

    #[test]
    fn stop_share_clears_objects_and_zeroes_the_session() {
        let (mut a, session) = started();
        a.commit(PRESENTER, "presenter", sa(session), 1, rect())
            .expect("draw");
        let rev = a.revision;
        let bytes = a.stop_share();
        assert!(!a.active);
        assert_eq!(a.share_session, 0);
        assert_eq!(a.presenter_id, 0);
        assert!(a.presenter_label.is_empty());
        assert!(!a.allow_viewers_annotate);
        assert!(a.objects.is_empty());
        assert!(a.index.is_empty());
        assert_eq!(
            a.revision,
            rev + 1,
            "the revision is bumped before the broadcast"
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &bytes),
            Ok(CanvasMsg::AnnotationStateBroadcast {
                active: false,
                share_session: 0,
                presenter_id: 0,
                allow_viewers_annotate: false,
                revision: rev + 1,
            })
        );
    }

    #[test]
    fn snapshot_stream_frames_state_first_then_objects_in_z_order() {
        let (mut a, session) = started();
        a.commit(PRESENTER, "presenter", sa(session), 1, rect())
            .expect("p1");
        a.set_allow_viewers(PRESENTER, "presenter", true)
            .expect("grant");
        a.commit(VIEWER, "viewer", sa(session), 5, rect())
            .expect("v1");

        let stream = a.build_snapshot_stream().expect("snapshot fits");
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
            CanvasMsg::AnnotationStateBroadcast {
                active: true,
                share_session: session,
                presenter_id: PRESENTER,
                allow_viewers_annotate: true,
                revision: a.revision,
            },
            "the state broadcast must be the first frame"
        );
        assert_eq!(
            frames[1],
            CanvasMsg::ObjectCommitBroadcast {
                scope: sa(session),
                author: PRESENTER,
                local_seq: 1,
                z_order: 0,
                revision: a.revision,
                data: rect(),
            }
        );
        assert_eq!(
            frames[2],
            CanvasMsg::ObjectCommitBroadcast {
                scope: sa(session),
                author: VIEWER,
                local_seq: 5,
                z_order: 1,
                revision: a.revision,
                data: rect(),
            }
        );
    }

    #[test]
    fn snapshot_builder_aborts_past_the_cap_early() {
        let (mut a, session) = started();
        a.commit(PRESENTER, "presenter", sa(session), 1, rect())
            .expect("a");
        a.commit(PRESENTER, "presenter", sa(session), 2, rect())
            .expect("b");
        let full = a.build_snapshot_stream().expect("fits");
        assert_eq!(
            a.build_snapshot_stream_with_cap(full.len() - 1),
            Err(full.len())
        );
        assert_eq!(a.build_snapshot_stream_with_cap(full.len()), Ok(full));
    }

    #[test]
    fn the_2001st_object_is_refused() {
        let (mut a, session) = started();
        for seq in 0..MAX_OBJECTS_PER_PAGE as u32 {
            a.commit(PRESENTER, "presenter", sa(session), seq, rect())
                .expect("under the cap");
        }
        assert_eq!(a.objects.len(), MAX_OBJECTS_PER_PAGE);
        assert_eq!(
            a.commit(PRESENTER, "presenter", sa(session), 9999, rect()),
            Err(AnnReject::TooManyObjects)
        );
        assert_eq!(a.objects.len(), MAX_OBJECTS_PER_PAGE);
    }

    #[test]
    fn a_duplicate_object_id_is_invalid() {
        let (mut a, session) = started();
        a.commit(PRESENTER, "presenter", sa(session), 7, rect())
            .expect("first");
        assert_eq!(
            a.commit(PRESENTER, "presenter", sa(session), 7, rect()),
            Err(AnnReject::Invalid)
        );
        assert_eq!(
            a.erase(
                PRESENTER,
                "presenter",
                sa(session),
                ObjectId {
                    author: PRESENTER,
                    local_seq: 8
                }
            ),
            Err(AnnReject::Invalid)
        );
    }

    #[test]
    fn a_known_host_has_presenter_authority() {
        let mut a = AnnotationRoomState::new();
        let (session, _) = a.start_share("presenter", PRESENTER, HOST);
        a.commit(PRESENTER, "presenter", sa(session), 1, rect())
            .expect("draw");
        assert!(a.is_host(HOST));
        // The host may erase the presenter's object and clear the layer.
        assert!(
            a.erase(
                HOST,
                "host",
                sa(session),
                ObjectId {
                    author: PRESENTER,
                    local_seq: 1
                }
            )
            .is_ok()
        );
        assert!(a.set_allow_viewers(HOST, "host", true).is_ok());
        // With no host known (`0`), the presenter is the only authority.
        let (mut b, session_b) = started();
        assert!(!b.is_host(HOST));
        assert_eq!(
            b.set_allow_viewers(HOST, "host", true),
            Err(AnnReject::PermissionDenied)
        );
        assert_eq!(
            b.check_laser(HOST, "host", sa(session_b)),
            Err(AnnReject::PermissionDenied)
        );
        assert!(b.set_allow_viewers(PRESENTER, "presenter", true).is_ok());
        assert!(
            b.check_laser(HOST, "host", sa(session_b)).is_ok(),
            "once the presenter allows it, a viewer may laser"
        );
    }
}
