//! Reconnect state machine: tiered recovery with exponential backoff.
//!
//! Pure and deterministic: every method takes a caller-supplied monotonic
//! millisecond clock (now_ms). This module never reads a clock, sleeps, or
//! touches a socket — the media loop (Track B) polls it each iteration and
//! executes the returned action. While a rebuild is in flight the caller must
//! not execute a repeated action again; it reports the outcome instead.
//!
//! ## Tiers
//!
//! - **Tier 1 — subscriber rebuild** (`ReconnectAction::IceRestart`): a fresh
//!   subscriber offer (new ICE credentials via the SFU), publisher untouched.
//!   Entered from a debounced ICE disconnect (`ReconnectSm::on_ice_disconnected`
//!   stamps the first disconnect; the stamp must age past
//!   `policy.ice_debounce_ms` with media still disconnected before
//!   `ReconnectSm::tick` fires Tier 1) or from `ReconnectSm::on_ice_failed`
//!   when the pipeline/subscriber is known dead.
//! - **Tier 2 — full rebuild** (`ReconnectAction::RebuildAll`): seat reopen +
//!   publisher + subscriber. Entered when Tier 1 attempts are exhausted, on
//!   seat death (`ReconnectSm::on_seat_dead` / `tick` with `seat_alive == false`),
//!   or on each due retry in `ReconnectState::Reconnecting`.
//!
//! ## Caller (Track B) flow
//!
//! 1. Observe ICE disconnect -> `ReconnectSm::on_ice_disconnected`. ICE back ->
//!    `ReconnectSm::on_ice_connected` (clears the stamp only).
//! 2. Each media-loop iteration call `ReconnectSm::tick` with the current
//!    media-connected and seat-alive flags and execute a non-`ReconnectAction::None`
//!    action once. `tick` treats a first `seat_alive == false` as seat death
//!    (once per episode; the flag clears when a tick sees the seat alive or
//!    on `ReconnectSm::on_connected` — deliberately NOT on `manual_retry`,
//!    so a retry against a still-dead seat cannot bypass backoff), so the
//!    caller should only tick with a truthful seat flag after the seat has
//!    been opened. `ReconnectSm::on_seat_dead` is the explicit equivalent.
//! 3. Report the outcome: success -> `ReconnectSm::on_connected` (full reset to
//!    `ReconnectState::Connected`); failure -> `ReconnectSm::on_rebuild_failed`
//!    (Tier 1 again, escalation to Tier 2, next backoff-scheduled Tier 2
//!    attempt, or `ReconnectAction::GiveUp` + `ReconnectState::Failed` once the
//!    attempt count or the `policy.max_total_ms` budget since the first failure
//!    is exhausted — `GiveUp` is returned exactly once).
//! 4. On `GiveUp` the meeting screen stays up with Retry/Leave. Retry ->
//!    `ReconnectSm::manual_retry` (from `Failed` or `Reconnecting` only;
//!    `Cancelled` is terminal and never revives). Leave/teardown ->
//!    `ReconnectSm::cancel`: sticky `Cancelled`; afterwards every `tick`/`on_*`
//!    returns `ReconnectAction::None` and no method transitions out.
//!
//! Note the intentional asymmetry: entering Tier 2 returns
//! `ReconnectAction::RebuildAll` immediately while also recording
//! `next_at_ms = now + backoff(attempt)`. `ReconnectSm::tick` re-returns
//! `ReconnectAction::RebuildAll` at/after `next_at_ms` until the caller reports
//! an outcome, so the caller's in-flight guard is what dedupes execution.
//! Tier 1 has no such re-fire: `IceRestarting` ticks return `None` while awaiting
//! the outcome report (or a silent success via `tick(media_connected = true)`,
//! which resets to `Connected`).

/// Retry-backoff and tier budgets for [`ReconnectSm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// First Tier 2 delay (attempt 1), before jitter.
    pub base_ms: u64,
    /// Backoff multiplier numerator: delay(n) *= factor_num / factor_den.
    pub factor_num: u64,
    /// Backoff multiplier denominator (0 is treated as 1).
    pub factor_den: u64,
    /// Cap on the nominal (and, after jitter, the returned) delay.
    pub cap_ms: u64,
    /// Symmetric jitter bound in percent (20 -> nominal * [0.8, 1.2], clamped
    /// to `cap_ms`).
    pub jitter_pct: u32,
    /// Total budget in ms from the first failure until `GiveUp`.
    pub max_total_ms: u64,
    /// How long an ICE disconnect must persist before Tier 1 fires.
    pub ice_debounce_ms: u64,
    /// Tier 1 (subscriber-rebuild) attempts before escalating to Tier 2.
    pub max_ice_attempts: u32,
    /// Tier 2 attempts before `GiveUp`, regardless of the time budget.
    pub max_attempts: u32,
}

impl Default for ReconnectPolicy {
    /// 1s base, x2, 15s cap, +/-20% jitter, 75s total budget, 2.5s ICE
    /// debounce, 2 Tier 1 attempts, 8 Tier 2 attempts.
    fn default() -> Self {
        Self {
            base_ms: 1000,
            factor_num: 2,
            factor_den: 1,
            cap_ms: 15000,
            jitter_pct: 20,
            max_total_ms: 75000,
            ice_debounce_ms: 2500,
            max_ice_attempts: 2,
            max_attempts: 8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectState {
    /// Media is up (or was never lost). `attempt()` reads 0 here.
    Connected,
    /// A Tier 1 subscriber rebuild is in flight; `attempt` is the 1-based
    /// Tier 1 attempt counter (distinct from the Tier 2 attempt counter).
    IceRestarting { attempt: u32 },
    /// Tier 2 full rebuilds: `attempt` is the 1-based attempt being executed
    /// at/after `next_at_ms`; the caller reports its outcome.
    Reconnecting { attempt: u32, next_at_ms: u64 },
    /// Budget exhausted; `GiveUp` was returned exactly once on entry.
    Failed { attempts: u32 },
    /// Terminal (meeting left/torn down). Never transitions out.
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectAction {
    /// Nothing due; keep looping.
    None,
    /// Execute one Tier 1 subscriber rebuild, then report via
    /// `on_connected` / `on_rebuild_failed`.
    IceRestart,
    /// Execute one Tier 2 full rebuild (seat + publisher + subscriber), then
    /// report via `on_connected` / `on_rebuild_failed`.
    RebuildAll,
    /// Budget exhausted (returned once, on entering `Failed`). Show Retry/Leave.
    GiveUp,
}

/// Deterministic reconnect state machine. See the module docs for the exact
/// caller flow and tier semantics.
pub struct ReconnectSm {
    policy: ReconnectPolicy,
    state: ReconnectState,
    /// Tier 1 attempts used in the current episode (mirrors the
    /// `IceRestarting { attempt }` payload while in that state).
    ice_attempts: u32,
    /// Current Tier 2 attempt (mirrors the `Reconnecting`/`Failed` payload;
    /// retained through `Cancelled` so `attempt()` stays meaningful there).
    total_attempts: u32,
    /// First-failure timestamp; the `max_total_ms` budget is measured from here.
    started_at: Option<u64>,
    /// First ICE-disconnect stamp of the current episode, if any.
    ice_disconnected_since: Option<u64>,
    /// Seat-death already signalled this episode (dedupes `tick` polling).
    seat_dead_reported: bool,
    /// LCG state for backoff jitter (seeded in `new`; not reset by reconnects).
    rng: u64,
}

impl ReconnectSm {
    /// New machine in [`ReconnectState::Connected`]. `seed` seeds the jitter LCG.
    pub fn new(policy: ReconnectPolicy, seed: u64) -> Self {
        Self {
            policy,
            state: ReconnectState::Connected,
            ice_attempts: 0,
            total_attempts: 0,
            started_at: None,
            ice_disconnected_since: None,
            seat_dead_reported: false,
            rng: seed,
        }
    }

    pub fn state(&self) -> ReconnectState {
        self.state
    }

    /// Current attempt count: the Tier 1 counter in `IceRestarting`, the
    /// Tier 2 counter in `Reconnecting`/`Failed` (and the last Tier 2 counter
    /// in `Cancelled`), and 0 when `Connected`.
    pub fn attempt(&self) -> u32 {
        match self.state {
            ReconnectState::Connected => 0,
            ReconnectState::IceRestarting { attempt } => attempt,
            ReconnectState::Reconnecting { attempt, .. } => attempt,
            ReconnectState::Failed { attempts } => attempts,
            ReconnectState::Cancelled => self.total_attempts,
        }
    }

    /// A rebuild (any tier) succeeded, or media is simply back: reset to
    /// `Connected`, clearing timers and both attempt counters. No-op from
    /// `Cancelled` (sticky) and `Failed` (only `manual_retry` leaves `Failed`).
    pub fn on_connected(&mut self, _now_ms: u64) {
        if matches!(
            self.state,
            ReconnectState::Cancelled | ReconnectState::Failed { .. }
        ) {
            return;
        }
        self.reset_connected();
    }

    /// Stamp the first ICE disconnect of this episode (later calls while a
    /// stamp is pending are ignored). Does not change the state by itself;
    /// `tick` fires Tier 1 once the stamp ages past the debounce. No-op from
    /// `Failed`/`Cancelled`.
    pub fn on_ice_disconnected(&mut self, now_ms: u64) {
        if matches!(
            self.state,
            ReconnectState::Cancelled | ReconnectState::Failed { .. }
        ) {
            return;
        }
        if self.ice_disconnected_since.is_none() {
            self.ice_disconnected_since = Some(now_ms);
        }
    }

    /// ICE recovered on its own: clear the debounce stamp only. The state is
    /// unchanged — after a successful Tier 1 restart the caller still reports
    /// success via `on_connected` (or a `tick` with `media_connected = true`).
    /// No-op from `Cancelled`.
    pub fn on_ice_connected(&mut self, _now_ms: u64) {
        if matches!(self.state, ReconnectState::Cancelled) {
            return;
        }
        self.ice_disconnected_since = None;
    }

    /// Media/signalling is known dead (pipeline not alive or ICE `Failed`):
    /// start the next Tier 1 attempt if any remain, else escalate to Tier 2
    /// attempt 1 (due `now + backoff(1)`, but returned immediately — see the
    /// module docs on the Tier 2 re-fire). Returns `None` from `Reconnecting`
    /// (Tier 2 already owns recovery), `Failed`, and `Cancelled`.
    pub fn on_ice_failed(&mut self, now_ms: u64) -> ReconnectAction {
        match self.state {
            ReconnectState::Connected | ReconnectState::IceRestarting { .. } => {}
            ReconnectState::Reconnecting { .. }
            | ReconnectState::Failed { .. }
            | ReconnectState::Cancelled => return ReconnectAction::None,
        }
        self.ensure_started(now_ms);
        if self.ice_attempts < self.policy.max_ice_attempts {
            self.ice_attempts += 1;
            self.state = ReconnectState::IceRestarting {
                attempt: self.ice_attempts,
            };
            ReconnectAction::IceRestart
        } else {
            let delay = self.backoff_delay_ms(1);
            self.enter_reconnecting(1, now_ms.saturating_add(delay));
            ReconnectAction::RebuildAll
        }
    }

    /// The rebuild just executed (Tier 1 or Tier 2) failed. Tier 1 failure
    /// retries Tier 1 or escalates to Tier 2 attempt 1. Tier 2 failure either
    /// schedules the next attempt at `now + backoff(attempt + 1)` (returns
    /// `None` until `tick` reaches it) or, when `attempt` reaches
    /// `policy.max_attempts` or the `max_total_ms` budget since the first
    /// failure is exceeded, enters `Failed` and returns `GiveUp` exactly once.
    /// Returns `None` from `Connected`, `Failed`, and `Cancelled`.
    pub fn on_rebuild_failed(&mut self, now_ms: u64) -> ReconnectAction {
        match self.state {
            ReconnectState::IceRestarting { .. } => {
                self.ensure_started(now_ms);
                if self.ice_attempts < self.policy.max_ice_attempts {
                    self.ice_attempts += 1;
                    self.state = ReconnectState::IceRestarting {
                        attempt: self.ice_attempts,
                    };
                    ReconnectAction::IceRestart
                } else {
                    let delay = self.backoff_delay_ms(1);
                    self.enter_reconnecting(1, now_ms.saturating_add(delay));
                    ReconnectAction::RebuildAll
                }
            }
            ReconnectState::Reconnecting { attempt, .. } => {
                let budget_exceeded = self
                    .started_at
                    .map(|start| now_ms.saturating_sub(start) > self.policy.max_total_ms)
                    .unwrap_or(false);
                if attempt >= self.policy.max_attempts || budget_exceeded {
                    self.state = ReconnectState::Failed { attempts: attempt };
                    self.total_attempts = attempt;
                    ReconnectAction::GiveUp
                } else {
                    let next_attempt = attempt + 1;
                    let delay = self.backoff_delay_ms(next_attempt);
                    self.enter_reconnecting(next_attempt, now_ms.saturating_add(delay));
                    ReconnectAction::None
                }
            }
            ReconnectState::Connected
            | ReconnectState::Failed { .. }
            | ReconnectState::Cancelled => ReconnectAction::None,
        }
    }

    /// Seat death observed (seat reader errored/closed): escalate straight to
    /// Tier 2 — the seat reopen is part of the full rebuild. From `Connected`
    /// or `IceRestarting` this enters `Reconnecting { attempt: 1, next_at_ms:
    /// now }` and returns `RebuildAll` immediately (no backoff consumed); from
    /// `Reconnecting` it keeps the attempt, moves `next_at_ms` to `now`, and
    /// returns `RebuildAll` now. Also sets the flag that dedupes `tick`
    /// seat-loss polling for this episode. Returns `None` from `Failed` and
    /// `Cancelled`. Call once per seat-death observation, not per loop tick.
    pub fn on_seat_dead(&mut self, now_ms: u64) -> ReconnectAction {
        match self.state {
            ReconnectState::Failed { .. } | ReconnectState::Cancelled => {
                // Remember the seat death even in Failed (manual_retry no
                // longer clears the flag), so a retry whose rebuild fails
                // with the seat still dead cannot bypass backoff via tick.
                self.seat_dead_reported = true;
                ReconnectAction::None
            }
            ReconnectState::Reconnecting { attempt, .. } => {
                self.ensure_started(now_ms);
                self.seat_dead_reported = true;
                self.enter_reconnecting(attempt, now_ms);
                ReconnectAction::RebuildAll
            }
            ReconnectState::Connected | ReconnectState::IceRestarting { .. } => {
                self.ensure_started(now_ms);
                self.seat_dead_reported = true;
                self.enter_reconnecting(1, now_ms);
                ReconnectAction::RebuildAll
            }
        }
    }

    /// Poll once per media-loop iteration. `media_connected` is the current
    /// pipeline/subscriber liveness; `seat_alive` is the current seat state.
    ///
    /// - `Failed`/`Cancelled` -> `None`, forever.
    /// - First `seat_alive == false` of an episode -> `on_seat_dead(now_ms)`
    ///   (see its docs); the flag clears when a tick sees the seat alive.
    /// - `Reconnecting` at/after `next_at_ms` -> `RebuildAll` (repeated until
    ///   the caller reports an outcome; dedupe while a rebuild is in flight).
    /// - `IceRestarting` with `media_connected` -> silent success: reset to
    ///   `Connected`, return `None`. Otherwise `None` while awaiting the
    ///   outcome report (a defensive debounce-aged stamp with zero Tier 1
    ///   attempts used is routed through `on_ice_failed`).
    /// - `Connected` with media up clears any pending ICE stamp. With media
    ///   down and a stamp aged past the debounce, fires the first Tier 1 via
    ///   `on_ice_failed`. `tick` never stamps a disconnect by itself — the
    ///   caller stamps via `on_ice_disconnected`.
    pub fn tick(
        &mut self,
        now_ms: u64,
        media_connected: bool,
        seat_alive: bool,
    ) -> ReconnectAction {
        if matches!(
            self.state,
            ReconnectState::Failed { .. } | ReconnectState::Cancelled
        ) {
            return ReconnectAction::None;
        }
        if seat_alive {
            self.seat_dead_reported = false;
        } else if !self.seat_dead_reported {
            return self.on_seat_dead(now_ms);
        }
        match self.state {
            ReconnectState::Reconnecting { next_at_ms, .. } => {
                if now_ms >= next_at_ms {
                    ReconnectAction::RebuildAll
                } else {
                    ReconnectAction::None
                }
            }
            ReconnectState::IceRestarting { .. } => {
                if media_connected {
                    self.reset_connected();
                    return ReconnectAction::None;
                }
                if self.ice_attempts == 0 && self.debounce_expired(now_ms) {
                    return self.on_ice_failed(now_ms);
                }
                ReconnectAction::None
            }
            ReconnectState::Connected => {
                if media_connected {
                    self.ice_disconnected_since = None;
                    return ReconnectAction::None;
                }
                if self.debounce_expired(now_ms) {
                    self.on_ice_failed(now_ms)
                } else {
                    ReconnectAction::None
                }
            }
            ReconnectState::Failed { .. } | ReconnectState::Cancelled => ReconnectAction::None,
        }
    }

    /// Sticky terminal `Cancelled` (Retry/Leave -> Leave, teardown). After
    /// this, `tick` and every `on_*` return `None` and never transition out;
    /// `manual_retry` does not revive `Cancelled`.
    pub fn cancel(&mut self) {
        self.state = ReconnectState::Cancelled;
        self.ice_disconnected_since = None;
    }

    /// User pressed Retry. From `Failed` or `Reconnecting`: reset both
    /// counters, restart the budget at `now`, enter
    /// `Reconnecting { attempt: 1, next_at_ms: now }`, and return `RebuildAll`
    /// for immediate execution. From `Connected`, `IceRestarting`, or
    /// `Cancelled`: no-op `None`.
    pub fn manual_retry(&mut self, now_ms: u64) -> ReconnectAction {
        match self.state {
            ReconnectState::Failed { .. } | ReconnectState::Reconnecting { .. } => {
                self.ice_attempts = 0;
                self.started_at = Some(now_ms);
                self.ice_disconnected_since = None;
                // seat_dead_reported deliberately NOT cleared: if the seat
                // is still dead, tick must not re-fire on_seat_dead and
                // bypass the backoff this retry just scheduled. It clears
                // on a seat-alive tick or on_connected.
                self.enter_reconnecting(1, now_ms);
                ReconnectAction::RebuildAll
            }
            ReconnectState::Connected
            | ReconnectState::IceRestarting { .. }
            | ReconnectState::Cancelled => ReconnectAction::None,
        }
    }

    /// Backoff for a 1-based attempt: `base_ms * (factor_num/factor_den)^(n-1)`
    /// capped at `cap_ms`, then +/- `jitter_pct`% via the seeded LCG, then
    /// clamped to `cap_ms` again — so a delay never exceeds the cap and at the
    /// cap the range is `[cap * (1 - jitter), cap]`. Consumes one LCG draw per
    /// call (even with zero jitter).
    fn backoff_delay_ms(&mut self, attempt: u32) -> u64 {
        let attempt = attempt.max(1);
        let factor_num = u128::from(self.policy.factor_num);
        let factor_den = u128::from(if self.policy.factor_den == 0 {
            1
        } else {
            self.policy.factor_den
        });
        let cap = u128::from(self.policy.cap_ms);
        let mut nominal = u128::from(self.policy.base_ms);
        for _ in 1..attempt {
            // Once at/above the cap with a non-shrinking factor the nominal
            // can only stay capped; stop early (also bounds huge attempts).
            if nominal >= cap && factor_num >= factor_den {
                break;
            }
            nominal = nominal * factor_num / factor_den;
        }
        let nominal = nominal.min(cap);
        if self.policy.jitter_pct == 0 {
            self.next_rng();
            return nominal as u64;
        }
        let draw = self.next_rng();
        let unit_permille = (draw >> 33) % 1000;
        let offset_permille = (unit_permille * u64::from(self.policy.jitter_pct) / 100).min(1000);
        let total_permille = if draw >> 63 == 1 {
            1000 - offset_permille
        } else {
            1000 + offset_permille
        };
        let jittered = nominal * u128::from(total_permille) / 1000;
        jittered.min(cap) as u64
    }

    fn next_rng(&mut self) -> u64 {
        self.rng = self
            .rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.rng
    }

    fn ensure_started(&mut self, now_ms: u64) {
        if self.started_at.is_none() {
            self.started_at = Some(now_ms);
        }
    }

    fn enter_reconnecting(&mut self, attempt: u32, next_at_ms: u64) {
        self.state = ReconnectState::Reconnecting {
            attempt,
            next_at_ms,
        };
        self.total_attempts = attempt;
        // A pending ICE stamp is meaningless once Tier 2 owns recovery.
        self.ice_disconnected_since = None;
    }

    fn debounce_expired(&self, now_ms: u64) -> bool {
        match self.ice_disconnected_since {
            Some(since) => now_ms.saturating_sub(since) >= self.policy.ice_debounce_ms,
            None => false,
        }
    }

    fn reset_connected(&mut self) {
        self.state = ReconnectState::Connected;
        self.ice_attempts = 0;
        self.total_attempts = 0;
        self.started_at = None;
        self.ice_disconnected_since = None;
        self.seat_dead_reported = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy_jitter0() -> ReconnectPolicy {
        ReconnectPolicy {
            jitter_pct: 0,
            ..ReconnectPolicy::default()
        }
    }

    /// Drive a `Reconnecting` machine (freshly entered at attempt 1) through
    /// due-tick -> failed cycles until it gives up; returns (give_up_count, now).
    fn exhaust(sm: &mut ReconnectSm, mut now: u64) -> (u32, u64) {
        let mut give_ups = 0;
        for _ in 0..32 {
            assert_eq!(sm.tick(now, false, true), ReconnectAction::RebuildAll);
            if sm.on_rebuild_failed(now) == ReconnectAction::GiveUp {
                give_ups += 1;
                break;
            }
            match sm.state() {
                ReconnectState::Reconnecting { next_at_ms, .. } => now = next_at_ms,
                other => panic!("unexpected state {other:?}"),
            }
        }
        (give_ups, now)
    }

    #[test]
    fn backoff_progression_caps_at_15s() {
        let mut sm = ReconnectSm::new(policy_jitter0(), 42);
        let delays: Vec<u64> = (1..=6).map(|a| sm.backoff_delay_ms(a)).collect();
        assert_eq!(delays, [1000, 2000, 4000, 8000, 15000, 15000]);
    }

    #[test]
    fn backoff_jitter_stays_within_bounds() {
        let mut sm = ReconnectSm::new(ReconnectPolicy::default(), 0x1234_5678);
        let nominals = [
            1000u64, 2000, 4000, 8000, 15000, 15000, 15000, 15000, 15000, 15000, 15000, 15000,
        ];
        for (i, &nominal) in nominals.iter().enumerate() {
            let delay = sm.backoff_delay_ms((i + 1) as u32);
            let (lo, hi) = if nominal >= 15000 {
                // At the cap: jitter can only pull down (clamped at cap above).
                (12000, 15000)
            } else {
                (nominal * 8 / 10, nominal * 12 / 10)
            };
            assert!(
                (lo..=hi).contains(&delay),
                "attempt {} delay {delay} outside [{lo}, {hi}]",
                i + 1
            );
        }
    }

    #[test]
    fn tier1_debounce_then_two_restarts_then_tier2() {
        let mut sm = ReconnectSm::new(policy_jitter0(), 7);
        sm.on_connected(0);
        sm.on_ice_disconnected(1000);
        // Before the 2500ms debounce expires: nothing.
        assert_eq!(sm.tick(3499, false, true), ReconnectAction::None);
        assert_eq!(sm.state(), ReconnectState::Connected);
        // At the debounce boundary: first Tier 1 attempt.
        assert_eq!(sm.tick(3500, false, true), ReconnectAction::IceRestart);
        assert_eq!(sm.state(), ReconnectState::IceRestarting { attempt: 1 });
        assert_eq!(sm.attempt(), 1);
        // Tier 1 failure -> second (final) Tier 1 attempt.
        assert_eq!(sm.on_rebuild_failed(3500), ReconnectAction::IceRestart);
        assert_eq!(sm.state(), ReconnectState::IceRestarting { attempt: 2 });
        // Second Tier 1 failure -> Tier 2 attempt 1, due after backoff(1)=1000ms.
        assert_eq!(sm.on_rebuild_failed(3500), ReconnectAction::RebuildAll);
        assert_eq!(
            sm.state(),
            ReconnectState::Reconnecting {
                attempt: 1,
                next_at_ms: 4500
            }
        );
        assert_eq!(sm.tick(4499, false, true), ReconnectAction::None);
        assert_eq!(sm.tick(4500, false, true), ReconnectAction::RebuildAll);
        // Success resets everything; a later disconnect starts Tier 1 at 1 again.
        sm.on_connected(4500);
        assert_eq!(sm.state(), ReconnectState::Connected);
        assert_eq!(sm.attempt(), 0);
        sm.on_ice_disconnected(5000);
        assert_eq!(sm.tick(7500, false, true), ReconnectAction::IceRestart);
        assert_eq!(sm.state(), ReconnectState::IceRestarting { attempt: 1 });
    }

    #[test]
    fn ice_connected_clears_stamp_and_tick_success_resets_tier1() {
        let mut sm = ReconnectSm::new(policy_jitter0(), 7);
        sm.on_ice_disconnected(0);
        sm.on_ice_connected(1000);
        // Stamp cleared: even long past the debounce nothing fires.
        assert_eq!(sm.tick(100_000, false, true), ReconnectAction::None);
        assert_eq!(sm.state(), ReconnectState::Connected);

        // Silent Tier 1 success reported purely via tick(media_connected).
        sm.on_ice_disconnected(200_000);
        assert_eq!(sm.tick(202_500, false, true), ReconnectAction::IceRestart);
        assert_eq!(sm.state(), ReconnectState::IceRestarting { attempt: 1 });
        assert_eq!(sm.tick(203_000, true, true), ReconnectAction::None);
        assert_eq!(sm.state(), ReconnectState::Connected);
        assert_eq!(sm.attempt(), 0);
    }

    #[test]
    fn budget_exhaustion_gives_up_exactly_once_then_sticks() {
        let mut sm = ReconnectSm::new(policy_jitter0(), 7);
        assert_eq!(sm.on_seat_dead(0), ReconnectAction::RebuildAll);
        let (give_ups, now) = exhaust(&mut sm, 0);
        assert_eq!(give_ups, 1);
        assert_eq!(sm.state(), ReconnectState::Failed { attempts: 8 });
        assert_eq!(sm.attempt(), 8);
        // Failed is sticky: no repeat GiveUp, no tick action, ever.
        assert_eq!(sm.tick(now + 1_000_000, false, true), ReconnectAction::None);
        assert_eq!(sm.on_rebuild_failed(now + 1_000_000), ReconnectAction::None);
        assert_eq!(sm.on_ice_failed(now + 1_000_000), ReconnectAction::None);
        assert_eq!(sm.state(), ReconnectState::Failed { attempts: 8 });
    }

    #[test]
    fn time_budget_gives_up_before_attempt_cap() {
        let policy = ReconnectPolicy {
            max_attempts: 100,
            jitter_pct: 0,
            ..ReconnectPolicy::default()
        };
        let mut sm = ReconnectSm::new(policy, 7);
        assert_eq!(sm.on_seat_dead(1000), ReconnectAction::RebuildAll);
        // First failure lands 75001ms after the first failure: budget exceeded
        // even though attempt 1 of 100 is nowhere near the attempt cap.
        assert_eq!(sm.on_rebuild_failed(1000 + 75001), ReconnectAction::GiveUp);
        assert_eq!(sm.state(), ReconnectState::Failed { attempts: 1 });
    }

    #[test]
    fn manual_retry_from_failed_restarts_immediately() {
        let policy = ReconnectPolicy {
            max_attempts: 100,
            jitter_pct: 0,
            ..ReconnectPolicy::default()
        };
        let mut sm = ReconnectSm::new(policy, 7);
        assert_eq!(sm.on_seat_dead(1000), ReconnectAction::RebuildAll);
        assert_eq!(sm.on_rebuild_failed(1000 + 75001), ReconnectAction::GiveUp);
        // Retry: fresh budget, attempt 1 due right now.
        assert_eq!(sm.manual_retry(200_000), ReconnectAction::RebuildAll);
        assert_eq!(
            sm.state(),
            ReconnectState::Reconnecting {
                attempt: 1,
                next_at_ms: 200_000
            }
        );
        sm.on_connected(200_500);
        assert_eq!(sm.state(), ReconnectState::Connected);
        // Manual retry is a no-op from Connected.
        assert_eq!(sm.manual_retry(300_000), ReconnectAction::None);
        assert_eq!(sm.state(), ReconnectState::Connected);
    }

    #[test]
    fn manual_retry_does_not_let_a_dead_seat_bypass_backoff() {
        // Seat dies -> Tier2 attempt 1 now; exhaust a tiny budget to Failed;
        // manual_retry (immediate Tier2); that rebuild fails with the seat
        // STILL dead: tick must wait out the backoff for attempt 2 instead
        // of re-firing Tier2 at once via the seat-dead trigger.
        let policy = ReconnectPolicy {
            max_attempts: 2,
            max_total_ms: 1_000_000,
            ..Default::default()
        };
        let mut sm = ReconnectSm::new(policy, 7);
        assert_eq!(sm.on_seat_dead(0), ReconnectAction::RebuildAll);
        assert!(sm.seat_dead_reported);
        assert_eq!(sm.on_rebuild_failed(0), ReconnectAction::None);
        // A seat-alive tick before attempt 2 clears the flag, so the latch
        // asserted after Failed below can only come from the Failed arm of
        // on_seat_dead — reverting that arm alone turns this test red.
        assert_eq!(sm.tick(1_000, false, true), ReconnectAction::None);
        assert!(!sm.seat_dead_reported);
        // Seat alive again at the due tick: no seat-death re-latch from
        // tick's own seat path, so the flag stays clear into Failed and
        // only the Failed arm of on_seat_dead below can set it.
        assert_eq!(sm.tick(20_000, false, true), ReconnectAction::RebuildAll);
        assert_eq!(
            sm.on_rebuild_failed(20_000),
            ReconnectAction::GiveUp,
            "attempt budget exhausted"
        );
        assert!(matches!(sm.state(), ReconnectState::Failed { .. }));
        // A seat death observed while Failed still latches the flag.
        assert_eq!(sm.on_seat_dead(21_000), ReconnectAction::None);
        assert!(sm.seat_dead_reported, "the Failed arm must latch the flag");
        assert_eq!(sm.manual_retry(22_000), ReconnectAction::RebuildAll);
        assert_eq!(sm.on_rebuild_failed(22_000), ReconnectAction::None);
        // Backoff for attempt 2 (due >= 1000ms out, jitter aside) must hold
        // even though the seat is still dead: tick before due is None.
        assert_eq!(sm.tick(22_010, false, false), ReconnectAction::None);
        // Once due, the scheduled attempt fires normally.
        assert_eq!(sm.tick(30_000, false, false), ReconnectAction::RebuildAll);
    }

    #[test]
    fn cancel_is_sticky_and_never_revives() {
        let mut sm = ReconnectSm::new(policy_jitter0(), 7);
        assert_eq!(sm.on_seat_dead(5000), ReconnectAction::RebuildAll);
        assert_eq!(
            sm.state(),
            ReconnectState::Reconnecting {
                attempt: 1,
                next_at_ms: 5000
            }
        );
        sm.cancel();
        assert_eq!(sm.state(), ReconnectState::Cancelled);
        // Far-future ticks (even seat-dead ones) and every on_* are inert.
        assert_eq!(sm.tick(10_000_000, false, false), ReconnectAction::None);
        assert_eq!(sm.on_ice_failed(10_000_000), ReconnectAction::None);
        assert_eq!(sm.on_rebuild_failed(10_000_000), ReconnectAction::None);
        assert_eq!(sm.on_seat_dead(10_000_000), ReconnectAction::None);
        assert_eq!(sm.manual_retry(10_000_000), ReconnectAction::None);
        sm.on_connected(10_000_000);
        sm.on_ice_disconnected(10_000_000);
        sm.on_ice_connected(10_000_000);
        assert_eq!(sm.state(), ReconnectState::Cancelled);
    }

    #[test]
    fn seat_dead_is_immediate_rebuildall() {
        // Explicit entry point from Connected.
        let mut sm = ReconnectSm::new(policy_jitter0(), 7);
        assert_eq!(sm.on_seat_dead(5000), ReconnectAction::RebuildAll);
        assert_eq!(
            sm.state(),
            ReconnectState::Reconnecting {
                attempt: 1,
                next_at_ms: 5000
            }
        );

        // Via tick polling: first seat_alive == false fires once; the machine
        // is now Reconnecting due immediately.
        let mut sm = ReconnectSm::new(policy_jitter0(), 7);
        assert_eq!(sm.tick(7000, true, false), ReconnectAction::RebuildAll);
        assert_eq!(
            sm.state(),
            ReconnectState::Reconnecting {
                attempt: 1,
                next_at_ms: 7000
            }
        );

        // From IceRestarting: seat death skips the rest of Tier 1.
        let mut sm = ReconnectSm::new(policy_jitter0(), 7);
        sm.on_ice_disconnected(0);
        assert_eq!(sm.tick(2500, false, true), ReconnectAction::IceRestart);
        assert_eq!(sm.on_seat_dead(2600), ReconnectAction::RebuildAll);
        assert_eq!(
            sm.state(),
            ReconnectState::Reconnecting {
                attempt: 1,
                next_at_ms: 2600
            }
        );
    }
}
