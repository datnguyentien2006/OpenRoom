//! The client transition barrier: drain the old room completely, wait a short
//! anti-herd jitter, then join the target room.
//!
//! A move never instantiates the next room's media while the previous room's
//! capture, playback, file worker or Win32 overlay is still live. The phase
//! machine makes that impossible: `ConnectTarget` is only produced after all
//! three teardown acknowledgements plus the jitter window have elapsed.

use std::collections::VecDeque;

use openroom_proto::breakout::{BreakoutMoveDirective, MoveReason, TransitionGrant};

/// The longest anti-herd delay, matching the shared protocol constant.
pub const MAX_ANTI_HERD_JITTER_MS: u64 = 300;
/// How long a Host broadcast toast stays on screen.
pub const BROADCAST_TOAST_MS: u64 = 8_000;
/// Most pending Help alerts the Host keeps at once.
pub const MAX_HELP_QUEUE: usize = 10;

/// A concrete destination for one transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionTarget {
    pub session_id: u32,
    pub revision: u64,
    /// 0 = Main, 1..=10 = a breakout room.
    pub room_index: u8,
    pub room_id: String,
    /// Parent (Main) room id; used for fallback when the target is gone.
    pub parent_room_id: String,
    pub transition_token: String,
    pub reason: MoveReason,
}

impl TransitionTarget {
    /// Build a target from a WS/datachannel move directive.
    pub fn from_directive(
        directive: &BreakoutMoveDirective,
        parent_room_id: impl Into<String>,
    ) -> Self {
        Self {
            session_id: directive.session_id,
            revision: directive.revision,
            room_index: directive.target_room_index,
            room_id: directive.target_room_id.clone(),
            parent_room_id: parent_room_id.into(),
            transition_token: directive.transition_token.clone(),
            reason: directive.reason,
        }
    }

    /// Build a target from a reconnect-affinity grant in `Issued`/snapshot.
    pub fn from_grant(
        grant: &TransitionGrant,
        revision: u64,
        parent_room_id: impl Into<String>,
    ) -> Self {
        Self {
            session_id: grant.session_id,
            revision,
            room_index: grant.target_room_index,
            room_id: grant.target_room_id.clone(),
            parent_room_id: parent_room_id.into(),
            transition_token: grant.transition_token.clone(),
            reason: grant.reason,
        }
    }
}

/// The strict sequential phases of one room switch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TransitionPhase {
    #[default]
    Idle,
    DrainingOldRoom {
        target: TransitionTarget,
        media_stopped: bool,
        files_cleaned: bool,
        overlay_closed: bool,
    },
    WaitingJitter {
        target: TransitionTarget,
        connect_at_ms: u64,
    },
    JoiningTarget {
        target: TransitionTarget,
    },
}

impl TransitionPhase {
    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub fn is_transitioning(&self) -> bool {
        !self.is_idle()
    }

    pub fn target(&self) -> Option<&TransitionTarget> {
        match self {
            Self::Idle => None,
            Self::DrainingOldRoom { target, .. }
            | Self::WaitingJitter { target, .. }
            | Self::JoiningTarget { target } => Some(target),
        }
    }
}

/// What the caller must do next after ticking/failing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionAction {
    /// Old room is fully drained and the jitter window elapsed: connect the
    /// new room now using `target.transition_token`.
    ConnectTarget(TransitionTarget),
    /// The target room refused the join (closed/full/gone): rejoin Main with a
    /// clear toast instead of stranding the user on the lobby screen.
    FallbackToMain { room_id: String, error: String },
}

/// Monotonic `(session_id, revision)` guard shared by WS and `or-rel`
/// notifications. A duplicate or stale notification is ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransitionDeduplicator {
    last: Option<(u32, u64)>,
}

impl TransitionDeduplicator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn should_accept(&mut self, session_id: u32, revision: u64) -> bool {
        let key = (session_id, revision);
        match self.last {
            Some(last) if key <= last => false,
            _ => {
                self.last = Some(key);
                true
            }
        }
    }

    pub fn last(&self) -> Option<(u32, u64)> {
        self.last
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// The client-side barrier. Pure: no clock, socket or UI is touched here; the
/// caller passes `now_ms`.
#[derive(Clone, Debug, Default)]
pub struct TransitionBarrier {
    phase: TransitionPhase,
    dedup: TransitionDeduplicator,
    jitter_ms: u64,
}

impl TransitionBarrier {
    pub fn new() -> Self {
        Self {
            phase: TransitionPhase::Idle,
            dedup: TransitionDeduplicator::new(),
            jitter_ms: 0,
        }
    }

    pub fn phase(&self) -> &TransitionPhase {
        &self.phase
    }

    pub fn phase_mut(&mut self) -> &mut TransitionPhase {
        &mut self.phase
    }

    pub fn dedup(&self) -> &TransitionDeduplicator {
        &self.dedup
    }

    /// Begin a transition to `target`. Returns `false` when a transition is
    /// already in flight or the `(session_id, revision)` is stale/duplicate.
    /// `jitter_ms` is clamped to the shared 0..=300 ms bound.
    pub fn begin_transition(
        &mut self,
        target: TransitionTarget,
        jitter_ms: u64,
        _now_ms: u64,
    ) -> bool {
        if !self.phase.is_idle() {
            return false;
        }
        if !self.dedup.should_accept(target.session_id, target.revision) {
            return false;
        }
        self.jitter_ms = jitter_ms.min(MAX_ANTI_HERD_JITTER_MS);
        self.phase = TransitionPhase::DrainingOldRoom {
            target,
            media_stopped: false,
            files_cleaned: false,
            overlay_closed: false,
        };
        true
    }

    pub fn mark_media_stopped(&mut self) {
        if let TransitionPhase::DrainingOldRoom { media_stopped, .. } = &mut self.phase {
            *media_stopped = true;
        }
    }

    pub fn mark_files_cleaned(&mut self) {
        if let TransitionPhase::DrainingOldRoom { files_cleaned, .. } = &mut self.phase {
            *files_cleaned = true;
        }
    }

    pub fn mark_overlay_closed(&mut self) {
        if let TransitionPhase::DrainingOldRoom { overlay_closed, .. } = &mut self.phase {
            *overlay_closed = true;
        }
    }

    /// Advance the barrier. Never emits `ConnectTarget` before all three
    /// teardown facts are acknowledged and the jitter window has elapsed.
    pub fn tick(&mut self, now_ms: u64) -> Option<TransitionAction> {
        match &self.phase {
            TransitionPhase::DrainingOldRoom {
                media_stopped,
                files_cleaned,
                overlay_closed,
                ..
            } if *media_stopped && *files_cleaned && *overlay_closed => {
                let target = match std::mem::replace(&mut self.phase, TransitionPhase::Idle) {
                    TransitionPhase::DrainingOldRoom { target, .. } => target,
                    _ => unreachable!("matched DrainingOldRoom"),
                };
                let connect_at_ms = now_ms.saturating_add(self.jitter_ms);
                if self.jitter_ms == 0 {
                    self.phase = TransitionPhase::JoiningTarget {
                        target: target.clone(),
                    };
                    return Some(TransitionAction::ConnectTarget(target));
                }
                self.phase = TransitionPhase::WaitingJitter {
                    target,
                    connect_at_ms,
                };
                None
            }
            TransitionPhase::WaitingJitter {
                target,
                connect_at_ms,
            } if now_ms >= *connect_at_ms => {
                let target = target.clone();
                self.phase = TransitionPhase::JoiningTarget {
                    target: target.clone(),
                };
                Some(TransitionAction::ConnectTarget(target))
            }
            _ => None,
        }
    }

    /// The target join succeeded: return to `Idle`.
    pub fn on_target_joined(&mut self) -> bool {
        match self.phase {
            TransitionPhase::JoiningTarget { .. } => {
                self.phase = TransitionPhase::Idle;
                true
            }
            _ => false,
        }
    }

    /// The target join failed (410/404/refused): fall back to the parent Main
    /// room and return to `Idle`.
    pub fn on_target_failed(&mut self, err: impl Into<String>) -> Option<TransitionAction> {
        let error = err.into();
        match &self.phase {
            TransitionPhase::JoiningTarget { target }
            | TransitionPhase::WaitingJitter { target, .. }
            | TransitionPhase::DrainingOldRoom { target, .. } => {
                let room_id = target.parent_room_id.clone();
                self.phase = TransitionPhase::Idle;
                Some(TransitionAction::FallbackToMain { room_id, error })
            }
            TransitionPhase::Idle => None,
        }
    }

    /// Cancel without connecting anywhere (user left/call ended).
    pub fn reset(&mut self) {
        self.phase = TransitionPhase::Idle;
    }
}

/// Warn/alert tone for a breakout countdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerTone {
    Normal,
    Amber,
    Danger,
}

/// Format seconds as `MM:SS` (minutes may exceed two digits for long calls).
pub fn format_mmss(total_secs: u32) -> String {
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// Whether a closing countdown has entered its warning state.
pub fn is_countdown_warning(closing: bool, remaining_secs: u32) -> bool {
    closing && remaining_secs <= 10
}

/// Tone shown for the in-breakout timer: red under 5 s, amber up to 10 s while
/// closing, normal otherwise.
pub fn countdown_tone(closing: bool, remaining_secs: u32) -> TimerTone {
    if !closing {
        TimerTone::Normal
    } else if remaining_secs <= 5 {
        TimerTone::Danger
    } else if remaining_secs <= 10 {
        TimerTone::Amber
    } else {
        TimerTone::Normal
    }
}

/// Whether a Host broadcast toast is still visible at `now_ms`.
pub fn toast_alive(started_at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(started_at_ms) < BROADCAST_TOAST_MS
}

/// One help request in the Host's queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelpAlert {
    pub session_id: u32,
    pub room_index: u8,
    pub requester_id: u64,
    pub requester_name: String,
    pub received_at_ms: u64,
}

/// Host-side help alert queue: at most 10 entries, deduplicated per room.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HelpQueue {
    entries: VecDeque<HelpAlert>,
}

impl HelpQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &HelpAlert> {
        self.entries.iter()
    }

    /// Push a help alert. A second alert from the same room replaces the
    /// earlier one (one slot per room); the queue never exceeds 10 entries.
    pub fn push(&mut self, alert: HelpAlert) {
        self.entries
            .retain(|a| !(a.session_id == alert.session_id && a.room_index == alert.room_index));
        if self.entries.len() >= MAX_HELP_QUEUE {
            self.entries.pop_front();
        }
        self.entries.push_back(alert);
    }

    /// Remove the alert for `room_index` (after the Host joins/replies).
    pub fn dismiss_room(&mut self, room_index: u8) {
        self.entries.retain(|a| a.room_index != room_index);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(rev: u64) -> TransitionTarget {
        TransitionTarget {
            session_id: 4,
            revision: rev,
            room_index: 2,
            room_id: "main--b4-2".into(),
            parent_room_id: "main".into(),
            transition_token: "0123456789abcdef0123456789abcdef".into(),
            reason: MoveReason::Assigned,
        }
    }

    #[test]
    fn connect_waits_for_all_three_teardown_facts() {
        let mut b = TransitionBarrier::new();
        assert!(b.begin_transition(target(1), 50, 100));
        assert_eq!(b.tick(100), None);
        b.mark_media_stopped();
        assert_eq!(b.tick(100), None);
        b.mark_files_cleaned();
        assert_eq!(b.tick(100), None);
        // Overlay still open: ticking far in the future changes nothing.
        assert_eq!(b.tick(10_000), None);
        b.mark_overlay_closed();
        // All facts true: enter jitter wait, no connect yet.
        assert_eq!(b.tick(10_000), None);
        assert!(matches!(
            b.phase(),
            TransitionPhase::WaitingJitter {
                connect_at_ms: 10_050,
                ..
            }
        ));
        // Before the jitter elapses: still no connect.
        assert_eq!(b.tick(10_049), None);
        match b.tick(10_050) {
            Some(TransitionAction::ConnectTarget(t)) => {
                assert_eq!(t.room_id, "main--b4-2");
                assert_eq!(t.transition_token, "0123456789abcdef0123456789abcdef");
            }
            other => panic!("expected ConnectTarget, got {other:?}"),
        }
        assert!(matches!(b.phase(), TransitionPhase::JoiningTarget { .. }));
        assert!(b.on_target_joined());
        assert!(b.phase().is_idle());
    }

    #[test]
    fn zero_jitter_connects_on_the_tick_after_drain() {
        let mut b = TransitionBarrier::new();
        assert!(b.begin_transition(target(1), 0, 0));
        b.mark_media_stopped();
        b.mark_files_cleaned();
        b.mark_overlay_closed();
        assert!(matches!(
            b.tick(1),
            Some(TransitionAction::ConnectTarget(_))
        ));
    }

    #[test]
    fn jitter_is_clamped_to_the_shared_ceiling() {
        let mut b = TransitionBarrier::new();
        assert!(b.begin_transition(target(1), 99_999, 0));
        b.mark_media_stopped();
        b.mark_files_cleaned();
        b.mark_overlay_closed();
        assert_eq!(b.tick(0), None);
        assert!(matches!(
            b.phase(),
            TransitionPhase::WaitingJitter {
                connect_at_ms: 300,
                ..
            }
        ));
        assert_eq!(b.tick(299), None);
        assert!(matches!(
            b.tick(300),
            Some(TransitionAction::ConnectTarget(_))
        ));
    }

    #[test]
    fn duplicate_and_stale_directives_never_start_a_second_transition() {
        let mut b = TransitionBarrier::new();
        assert!(b.begin_transition(target(2), 0, 0));
        // In-flight barrier refuses another begin.
        assert!(!b.begin_transition(target(3), 0, 0));
        b.mark_media_stopped();
        b.mark_files_cleaned();
        b.mark_overlay_closed();
        let _ = b.tick(0);
        assert!(b.on_target_joined());

        // Same (session_id, revision) is a duplicate delivery (WS + or-rel).
        assert!(!b.begin_transition(target(2), 0, 10));
        // Older revision is stale.
        assert!(!b.begin_transition(target(1), 0, 10));
        // Newer revision is accepted.
        assert!(b.begin_transition(target(3), 0, 10));
    }

    #[test]
    fn a_failed_target_falls_back_to_main() {
        let mut b = TransitionBarrier::new();
        assert!(b.begin_transition(target(1), 0, 0));
        b.mark_media_stopped();
        b.mark_files_cleaned();
        b.mark_overlay_closed();
        let _ = b.tick(0);
        let action = b.on_target_failed("410 room ended").unwrap();
        assert_eq!(
            action,
            TransitionAction::FallbackToMain {
                room_id: "main".into(),
                error: "410 room ended".into()
            }
        );
        assert!(b.phase().is_idle());
        assert_eq!(b.on_target_failed("again"), None);
    }

    #[test]
    fn a_directive_converts_to_a_target() {
        let d = BreakoutMoveDirective {
            session_id: 9,
            revision: 12,
            target_room_index: 1,
            target_room_id: "r--b9-1".into(),
            transition_token: "tok".into(),
            reason: MoveReason::HostMoved,
        };
        let t = TransitionTarget::from_directive(&d, "r");
        assert_eq!(t.room_index, 1);
        assert_eq!(t.parent_room_id, "r");
        assert_eq!(t.reason, MoveReason::HostMoved);
    }

    #[test]
    fn banner_timers_and_toast_expiry_are_pure() {
        assert_eq!(format_mmss(0), "00:00");
        assert_eq!(format_mmss(65), "01:05");
        assert_eq!(format_mmss(6_000), "100:00");
        assert!(!is_countdown_warning(false, 3));
        assert!(!is_countdown_warning(true, 30));
        assert!(is_countdown_warning(true, 10));
        assert_eq!(countdown_tone(false, 3), TimerTone::Normal);
        assert_eq!(countdown_tone(true, 30), TimerTone::Normal);
        assert_eq!(countdown_tone(true, 8), TimerTone::Amber);
        assert_eq!(countdown_tone(true, 4), TimerTone::Danger);
        assert!(toast_alive(1_000, 8_999));
        assert!(!toast_alive(1_000, 9_000));
    }

    #[test]
    fn help_queue_is_capped_and_deduplicated_per_room() {
        let mut q = HelpQueue::new();
        let alert = |room: u8, at: u64| HelpAlert {
            session_id: 1,
            room_index: room,
            requester_id: u64::from(room),
            requester_name: format!("p{room}"),
            received_at_ms: at,
        };
        for room in 1..=12 {
            q.push(alert(room, u64::from(room)));
        }
        assert_eq!(q.len(), MAX_HELP_QUEUE);
        // The oldest two fell off; rooms 3..=12 remain.
        assert!(!q.iter().any(|a| a.room_index <= 2));
        // A repeat from room 5 replaces its slot instead of adding one.
        q.push(alert(5, 99));
        assert_eq!(q.len(), MAX_HELP_QUEUE);
        assert_eq!(q.iter().filter(|a| a.room_index == 5).count(), 1);
        assert_eq!(
            q.iter().find(|a| a.room_index == 5).unwrap().received_at_ms,
            99
        );
        q.dismiss_room(5);
        assert!(!q.iter().any(|a| a.room_index == 5));
        q.clear();
        assert!(q.is_empty());
    }
}
