//! The reaction overlay: which reactions are on screen, and for how long.
//!
//! A broadcast reaction ([`openroom_proto::datachannel::DataChannelMsg::ReactionBroadcast`])
//! becomes an [`ActiveReaction`] here and lives for [`ReactionOverlayState::TTL_MS`]
//! milliseconds. This module owns that lifetime and nothing else — no
//! rendering, no clock of its own (every entry point takes the caller's
//! `now_ms`), and no transport. The UI layer prunes on its tick and asks
//! [`ReactionOverlayState::is_animating`] whether the overlay's animation
//! loop should still be running.
//!
//! Two caps keep a reaction storm from becoming a screenful: at most
//! [`ReactionOverlayState::MAX_PER_SENDER`] live reactions per participant
//! and [`ReactionOverlayState::MAX_ACTIVE_REACTIONS`] overall. Overflow
//! evicts the oldest entry — by birth time, both for a single sender and
//! globally — because the oldest reaction is the one closest to expiring
//! anyway, so evicting it costs the overlay the least.

use openroom_proto::datachannel::ReactionKind;

/// One live reaction on the overlay: who sent it, what it was, when it
/// appeared (the caller's monotonic milliseconds) and the SFU sequence of
/// the broadcast that carried it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveReaction {
    pub participant_id: String,
    pub kind: ReactionKind,
    pub born_ms: u64,
    pub seq: u32,
}

/// The set of reactions currently on screen, in arrival order.
#[derive(Clone, Debug, Default)]
pub struct ReactionOverlayState {
    active: Vec<ActiveReaction>,
}

impl ReactionOverlayState {
    /// How long a reaction stays on screen. An entry whose age reaches
    /// this is expired: `age >= TTL_MS` prunes, so the reaction is live at
    /// `born + TTL_MS - 1` and gone at `born + TTL_MS`.
    pub const TTL_MS: u64 = 2500;
    /// The overlay's hard ceiling, whatever the room size.
    pub const MAX_ACTIVE_REACTIONS: usize = 32;
    /// The most live reactions one participant may hold at once.
    pub const MAX_PER_SENDER: usize = 4;

    /// An empty overlay.
    pub fn new() -> Self {
        Self { active: Vec::new() }
    }

    /// Put a reaction on screen at `now_ms`.
    ///
    /// Expired entries are pruned first, so a sender at its cap whose
    /// oldest reaction has just expired keeps it (the expiry frees the
    /// slot before the cap is consulted). Then, if this sender already
    /// holds [`Self::MAX_PER_SENDER`] live reactions, their oldest is
    /// evicted; and if the overlay still holds
    /// [`Self::MAX_ACTIVE_REACTIONS`], the globally oldest entry is
    /// evicted. The new reaction is then appended.
    pub fn add(&mut self, participant_id: &str, kind: ReactionKind, seq: u32, now_ms: u64) {
        self.prune_expired(now_ms);
        let from_sender = self
            .active
            .iter()
            .filter(|r| r.participant_id == participant_id)
            .count();
        if from_sender >= Self::MAX_PER_SENDER
            && let Some(i) = oldest_index(&self.active, |r| r.participant_id == participant_id)
        {
            self.active.remove(i);
        }
        if self.active.len() >= Self::MAX_ACTIVE_REACTIONS
            && let Some(i) = oldest_index(&self.active, |_| true)
        {
            self.active.remove(i);
        }
        self.active.push(ActiveReaction {
            participant_id: participant_id.to_string(),
            kind,
            born_ms: now_ms,
            seq,
        });
    }

    /// Drop every entry aged at least [`Self::TTL_MS`] at `now_ms`.
    /// Returns whether anything was dropped. A `now_ms` earlier than an
    /// entry's birth (a regressed caller clock) ages it by zero, never by
    /// a wraparound, so nothing expires early and nothing panics.
    pub fn prune_expired(&mut self, now_ms: u64) -> bool {
        let before = self.active.len();
        self.active
            .retain(|r| now_ms.saturating_sub(r.born_ms) < Self::TTL_MS);
        self.active.len() != before
    }

    /// Whether anything is on screen. Pure emptiness: pruning is the
    /// caller's job each tick, so a reaction that expired since the last
    /// tick still counts here until the caller prunes — the return value
    /// answers "should the animation loop keep running", and the loop
    /// itself is what prunes.
    pub fn is_animating(&self) -> bool {
        !self.active.is_empty()
    }

    /// How far the oldest live reaction has travelled through its life:
    /// `0.0` with nothing on screen, otherwise the oldest entry's age as a
    /// fraction of [`Self::TTL_MS`], clamped to `0.0..=1.0`. The overlay's
    /// master timeline is the oldest reaction's, since when it expires
    /// the next oldest takes over the phase.
    pub fn progress(&self, now_ms: u64) -> f32 {
        let Some(i) = oldest_index(&self.active, |_| true) else {
            return 0.0;
        };
        let elapsed = now_ms.saturating_sub(self.active[i].born_ms);
        (elapsed as f32 / Self::TTL_MS as f32).clamp(0.0, 1.0)
    }

    /// Split the live reactions into the ones anchored to a visible tile
    /// and the overflow (senders with no tile on screen, whose reactions
    /// render against the stage instead). `visible` is the roster ids
    /// currently tiled; both halves preserve the overlay's arrival order.
    pub fn partition<'a>(
        &'a self,
        visible: &[&str],
    ) -> (Vec<&'a ActiveReaction>, Vec<&'a ActiveReaction>) {
        let mut tiled = Vec::new();
        let mut overflow = Vec::new();
        for reaction in &self.active {
            if visible.iter().any(|v| *v == reaction.participant_id) {
                tiled.push(reaction);
            } else {
                overflow.push(reaction);
            }
        }
        (tiled, overflow)
    }

    /// The live reactions, in arrival order.
    pub fn active(&self) -> &[ActiveReaction] {
        &self.active
    }

    /// How many reactions are on screen.
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Whether nothing is on screen.
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// Take everything down at once (leaving a room, say): the next
    /// reaction starts a fresh overlay.
    pub fn clear(&mut self) {
        self.active.clear();
    }
}

/// The index of the oldest (smallest `born_ms`) entry matching `pred`.
/// Ties go to the earliest arrival, which is the first of equals in the
/// vec, so the scan only replaces on a strictly smaller birth.
fn oldest_index(
    active: &[ActiveReaction],
    pred: impl Fn(&ActiveReaction) -> bool,
) -> Option<usize> {
    let mut oldest: Option<usize> = None;
    for (i, reaction) in active.iter().enumerate() {
        if !pred(reaction) {
            continue;
        }
        match oldest {
            Some(o) if active[o].born_ms <= reaction.born_ms => {}
            _ => oldest = Some(i),
        }
    }
    oldest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(state: &ReactionOverlayState) -> Vec<&str> {
        state
            .active()
            .iter()
            .map(|r| r.participant_id.as_str())
            .collect()
    }

    #[test]
    fn a_reaction_lives_until_its_age_reaches_the_ttl() {
        let mut state = ReactionOverlayState::new();
        assert!(!state.is_animating());
        assert_eq!(state.active_count(), 0);

        state.add("alice", ReactionKind::Heart, 1, 0);
        assert!(state.is_animating());
        assert_eq!(state.active_count(), 1);
        assert_eq!(state.active()[0].kind, ReactionKind::Heart);
        assert_eq!(state.active()[0].seq, 1);
        assert_eq!(state.active()[0].born_ms, 0);

        // One millisecond short of the TTL it is still live...
        assert!(!state.prune_expired(2499));
        assert!(state.is_animating());
        // ...and at exactly the TTL it expires.
        assert!(state.prune_expired(2500));
        assert!(!state.is_animating());
        assert_eq!(state.active_count(), 0);
        // Pruning an empty overlay reports no change.
        assert!(!state.prune_expired(2500));
    }

    #[test]
    fn add_prunes_expired_entries_before_applying_the_caps() {
        let mut state = ReactionOverlayState::new();
        state.add("alice", ReactionKind::Heart, 1, 0);
        // Alice's reaction expires at 2500; bob's add at that instant
        // prunes it without an explicit prune call.
        state.add("bob", ReactionKind::Clap, 2, 2500);
        assert_eq!(ids(&state), vec!["bob"]);
    }

    #[test]
    fn the_per_sender_cap_evicts_that_senders_oldest_not_the_global_one() {
        let mut state = ReactionOverlayState::new();
        // Bob is the globally oldest entry in the overlay.
        state.add("bob", ReactionKind::Heart, 90, 0);
        for seq in 1..=4 {
            state.add("alice", ReactionKind::Laugh, seq, 10 * u64::from(seq));
        }
        assert_eq!(state.active_count(), 5);
        // Alice's fifth evicts alice's oldest (seq 1), not bob's older one.
        state.add("alice", ReactionKind::ThumbsUp, 5, 50);
        assert_eq!(state.active_count(), 5);
        assert_eq!(ids(&state)[0], "bob", "bob's older reaction was evicted");
        let alice_seqs: Vec<u32> = state
            .active()
            .iter()
            .filter(|r| r.participant_id == "alice")
            .map(|r| r.seq)
            .collect();
        assert_eq!(alice_seqs, vec![2, 3, 4, 5]);
    }

    #[test]
    fn the_global_cap_evicts_the_oldest_entry() {
        let mut state = ReactionOverlayState::new();
        for i in 0..ReactionOverlayState::MAX_ACTIVE_REACTIONS {
            state.add(&format!("p{i}"), ReactionKind::Clap, i as u32, i as u64);
        }
        assert_eq!(
            state.active_count(),
            ReactionOverlayState::MAX_ACTIVE_REACTIONS
        );
        state.add("p32", ReactionKind::Clap, 32, 32);
        assert_eq!(
            state.active_count(),
            ReactionOverlayState::MAX_ACTIVE_REACTIONS,
            "the 33rd reaction grew the overlay past its cap"
        );
        assert!(
            !ids(&state).contains(&"p0"),
            "the oldest reaction survived the global eviction"
        );
        assert_eq!(ids(&state)[0], "p1");
        assert_eq!(ids(&state)[31], "p32");
    }

    #[test]
    fn partition_splits_tiled_from_overflow_in_arrival_order() {
        // A 50-seat room: every participant is a potential tile, but only
        // some are visible right now.
        let visible_ids: Vec<String> = (0..50).map(|i| format!("p{i}")).collect();
        let visible: Vec<&str> = visible_ids.iter().map(|s| s.as_str()).collect();

        let mut state = ReactionOverlayState::new();
        state.add("p49", ReactionKind::Heart, 1, 0);
        state.add("departed", ReactionKind::Clap, 2, 10);
        state.add("p0", ReactionKind::Laugh, 3, 20);
        state.add("offstage", ReactionKind::ThumbsUp, 4, 30);
        state.add("p25", ReactionKind::Heart, 5, 40);

        let (tiled, overflow) = state.partition(&visible);
        let tiled_ids: Vec<&str> = tiled.iter().map(|r| r.participant_id.as_str()).collect();
        let overflow_ids: Vec<&str> = overflow.iter().map(|r| r.participant_id.as_str()).collect();
        assert_eq!(tiled_ids, vec!["p49", "p0", "p25"]);
        assert_eq!(overflow_ids, vec!["departed", "offstage"]);

        // Nobody visible: everything is overflow, order preserved.
        let (tiled, overflow) = state.partition(&[]);
        assert!(tiled.is_empty());
        assert_eq!(overflow.len(), 5);
    }

    #[test]
    fn progress_is_the_oldest_reactions_age_fraction_clamped() {
        let mut state = ReactionOverlayState::new();
        assert_eq!(state.progress(0), 0.0);
        assert_eq!(state.progress(123_456), 0.0);

        state.add("alice", ReactionKind::Heart, 1, 1000);
        state.add("bob", ReactionKind::Clap, 2, 2000);
        assert_eq!(state.progress(1000), 0.0);
        let halfway = state.progress(2250);
        assert!(
            (halfway - 0.5).abs() < 1e-6,
            "progress at midpoint: {halfway}"
        );
        // The oldest reaction (alice, born 1000) drives the timeline:
        // at 3000 it is 80% through, whatever bob's age is.
        let late = state.progress(3000);
        assert!(
            (late - 0.8).abs() < 1e-6,
            "progress at 2000ms of age: {late}"
        );
        // Clamped past the end, and monotonic across the whole life.
        let mut previous = 0.0f32;
        for now in (1000..=3500).step_by(125) {
            let p = state.progress(now);
            assert!(
                p >= previous,
                "progress went backwards at {now}: {p} < {previous}"
            );
            assert!((0.0..=1.0).contains(&p));
            previous = p;
        }
        assert_eq!(state.progress(3500), 1.0);
        assert_eq!(state.progress(999_999), 1.0);
    }

    #[test]
    fn backwards_time_never_panics_or_expires_anything() {
        let mut state = ReactionOverlayState::new();
        state.add("alice", ReactionKind::Heart, 1, 5000);
        // A regressed clock ages the reaction by zero.
        assert!(!state.prune_expired(0));
        assert_eq!(state.progress(0), 0.0);
        state.add("bob", ReactionKind::Clap, 2, 100);
        assert_eq!(state.active_count(), 2);
        // The new (earlier-born) entry is the oldest, at age zero here.
        assert_eq!(state.progress(100), 0.0);
        // And a forward clock still expires both on schedule.
        assert!(state.prune_expired(5000 + ReactionOverlayState::TTL_MS));
        assert_eq!(state.active_count(), 0);
    }

    #[test]
    fn clear_takes_everything_down() {
        let mut state = ReactionOverlayState::new();
        state.add("alice", ReactionKind::Heart, 1, 0);
        state.add("bob", ReactionKind::Clap, 2, 1);
        state.clear();
        assert_eq!(state.active_count(), 0);
        assert!(!state.is_animating());
        assert!(state.is_empty());
    }
}
