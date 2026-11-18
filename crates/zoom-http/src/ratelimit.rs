//! Per-address admission limits for the two endpoints that mint state.
//!
//! `POST /api/rooms` creates a room and `POST /api/rooms/{id}/join` checks a
//! room password. Both are cheap for us and valuable to an attacker: the first
//! fills the process with rooms, the second is a password oracle once the room
//! ID is known (and IDs are short). The uniform refusal in `api.rs` stops the
//! join form from telling "no such room" from "wrong password"; this stops it
//! from being *tried* a hundred thousand times.
//!
//! # Two join budgets, deliberately different
//!
//! A single "joins per address per minute" counter would punish the honest case
//! it is most likely to meet: a large meeting arriving from one NAT address —
//! a school, an office — where every participant is a *successful* join.
//!
//! - **Failed joins, per (room, address).** Strict, and the one that stops
//!   guessing: only a refused join spends this budget, and it is counted per
//!   room so hammering one ID cannot lock a person out of another.
//! - **Total join attempts, per address, any room.** Much higher. It does not
//!   try to distinguish good from bad; it exists so that one address cannot make
//!   us do unbounded work, and a room's worth of legitimate joins must fit
//!   comfortably inside it.
//!
//! A successful join therefore spends only the total budget, which is sized for
//! meetings; a wrong password spends both.
//!
//! The window is a fixed minute, per address, in memory. It is deliberately the
//! smallest thing that works: one map, one counter per key, reset when the
//! minute changes. A restart forgets it, which is correct — a restart is not a
//! way to gain attempts in any useful sense, and the alternative is state to
//! persist for a defence that is not an accounting ledger.
//!
//! What it is not: a global defence. Addresses behind one NAT share a bucket,
//! and a botnet has more addresses than we have buckets. Anything more
//! elaborate belongs in `docs/before-public.md` (a real edge, not this loop).

use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// The three limits, in attempts per minute. Zero means "no limit" and is a
/// deliberate configuration, not an accident.
#[derive(Clone, Copy, Debug)]
pub struct RateLimitConfig {
    /// Refused joins allowed per room per address. The anti-guessing budget:
    /// only a join that was refused spends it.
    pub failed_joins_per_room_per_minute: u32,
    /// All join attempts per address, any room, refused or not. Sized for a
    /// whole meeting arriving from one address.
    pub join_attempts_per_address_per_minute: u32,
    /// Room creations per address.
    pub create_per_minute: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            // A person who mistypes a password does not need thirty tries; a
            // roomful of people behind one NAT can use the whole budget in a
            // minute without anyone being refused (a 20-person meeting is a few
            // dozen attempts with a reconnect or two each, and the budget is
            // sized to leave room for the larger plan).
            failed_joins_per_room_per_minute: 30,
            join_attempts_per_address_per_minute: 600,
            create_per_minute: 10,
        }
    }
}

pub struct RateLimiter {
    failed_joins: Window<(IpAddr, String)>,
    join_attempts: Window<IpAddr>,
    creates: Window<IpAddr>,
}

impl RateLimiter {
    pub fn new(cfg: RateLimitConfig) -> Self {
        Self {
            failed_joins: Window::new(cfg.failed_joins_per_room_per_minute),
            join_attempts: Window::new(cfg.join_attempts_per_address_per_minute),
            creates: Window::new(cfg.create_per_minute),
        }
    }

    /// Count one join attempt from `ip`, whatever the outcome. `false` = the
    /// address is over its total budget for the minute.
    pub fn allow_join_attempt(&self, ip: IpAddr, now: SystemTime) -> bool {
        self.join_attempts.allow(ip, now)
    }

    /// Has this `(room, address)` spent its budget of refused joins? Asked
    /// before the attempt; only [`Self::record_join_failure`] spends it.
    pub fn failed_joins_exhausted(&self, ip: IpAddr, room: &str, now: SystemTime) -> bool {
        self.failed_joins.is_exhausted((ip, room.to_string()), now)
    }

    /// Record that the join just attempted from `ip` for `room` was refused.
    pub fn record_join_failure(&self, ip: IpAddr, room: &str, now: SystemTime) {
        self.failed_joins.count((ip, room.to_string()), now);
    }

    /// Count one room creation from `ip`. `false` = over the limit.
    pub fn allow_create(&self, ip: IpAddr, now: SystemTime) -> bool {
        self.creates.allow(ip, now)
    }
}

struct Window<K> {
    limit: u32,
    seen: Mutex<HashMap<K, Bucket>>,
}

struct Bucket {
    minute: u64,
    count: u32,
}

fn minute_of(now: SystemTime) -> u64 {
    now.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
        / 60
}

impl<K: Eq + Hash + Clone> Window<K> {
    fn new(limit: u32) -> Self {
        Self {
            limit,
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Admit and count, in one step: `false` = over the limit.
    fn allow(&self, key: K, now: SystemTime) -> bool {
        if self.limit == 0 {
            return true;
        }
        self.bump(key, now)
    }

    /// Has the key already reached the limit? Counting stops at the limit, so
    /// this never grows a bucket further and cannot be used to spend a budget
    /// it was only asked about.
    fn is_exhausted(&self, key: K, now: SystemTime) -> bool {
        if self.limit == 0 {
            return false;
        }
        let minute = minute_of(now);
        let seen = self.seen.lock().unwrap();
        seen.get(&key)
            .filter(|b| b.minute == minute)
            .is_some_and(|b| b.count >= self.limit)
    }

    /// Count a refusal. Unlike [`Self::allow`] there is no refusal path: the
    /// caller has already performed the attempt.
    fn count(&self, key: K, now: SystemTime) {
        if self.limit == 0 {
            return;
        }
        let _ = self.bump(key, now);
    }

    /// Find or create the key's bucket for this minute, increment it if it has
    /// room, and report whether it had room. One implementation, so `allow`
    /// and `count` cannot drift apart.
    fn bump(&self, key: K, now: SystemTime) -> bool {
        let minute = minute_of(now);
        let mut seen = self.seen.lock().unwrap();
        // Drop last minute's buckets: without this the map is a list of every
        // key that has ever tried, for the life of the process.
        if seen.len() > 1024 {
            seen.retain(|_, b| b.minute == minute);
        }
        let bucket = seen.entry(key).or_insert(Bucket { minute, count: 0 });
        if bucket.minute != minute {
            bucket.minute = minute;
            bucket.count = 0;
        }
        if bucket.count >= self.limit {
            return false;
        }
        bucket.count += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn a_bucket_admits_its_limit_then_refuses_until_the_next_minute() {
        let rl = RateLimiter::new(RateLimitConfig {
            failed_joins_per_room_per_minute: 2,
            join_attempts_per_address_per_minute: 2,
            create_per_minute: 1,
        });
        let a = ip("203.0.113.7");

        assert!(rl.allow_join_attempt(a, at(120)));
        assert!(rl.allow_join_attempt(a, at(121)));
        assert!(
            !rl.allow_join_attempt(a, at(159)),
            "third attempt in the minute"
        );
        // The next minute is a fresh bucket, not a refund: the two attempts it
        // allows are new ones, and the third in that minute is refused.
        assert!(rl.allow_join_attempt(a, at(180)));
        assert!(rl.allow_join_attempt(a, at(181)));
        assert!(!rl.allow_join_attempt(a, at(182)));
    }

    #[test]
    fn addresses_and_endpoints_count_separately() {
        let rl = RateLimiter::new(RateLimitConfig {
            failed_joins_per_room_per_minute: 1,
            join_attempts_per_address_per_minute: 1,
            create_per_minute: 1,
        });
        let a = ip("127.0.0.1");
        let b = ip("127.0.0.2");
        assert!(rl.allow_join_attempt(a, at(0)));
        assert!(!rl.allow_join_attempt(a, at(0)));
        assert!(
            rl.allow_join_attempt(b, at(0)),
            "another address has its own bucket"
        );
        assert!(rl.allow_create(a, at(0)), "joins do not spend creates");
        assert!(!rl.allow_create(a, at(0)));
    }

    #[test]
    fn the_strict_budget_is_spent_by_refusals_only_and_is_per_room() {
        let rl = RateLimiter::new(RateLimitConfig {
            failed_joins_per_room_per_minute: 2,
            join_attempts_per_address_per_minute: 1000,
            create_per_minute: 0,
        });
        let a = ip("10.0.0.5");

        // Successes never touch it: this is a meeting arriving from one NAT.
        for _ in 0..50 {
            assert!(rl.allow_join_attempt(a, at(0)));
            assert!(!rl.failed_joins_exhausted(a, "team", at(0)));
        }

        rl.record_join_failure(a, "team", at(0));
        assert!(!rl.failed_joins_exhausted(a, "team", at(0)), "one of two");
        rl.record_join_failure(a, "team", at(0));
        assert!(rl.failed_joins_exhausted(a, "team", at(0)), "two of two");
        // Per room: another ID is not locked out by this one's guessing.
        assert!(!rl.failed_joins_exhausted(a, "other", at(0)));
        // And a failure in the next minute is a fresh budget.
        assert!(!rl.failed_joins_exhausted(a, "team", at(60)));
    }

    #[test]
    fn the_total_budget_bounds_one_address_however_the_joins_turn_out() {
        let rl = RateLimiter::new(RateLimitConfig {
            failed_joins_per_room_per_minute: 1000,
            join_attempts_per_address_per_minute: 3,
            create_per_minute: 0,
        });
        let a = ip("198.51.100.9");
        for _ in 0..3 {
            assert!(rl.allow_join_attempt(a, at(0)));
        }
        assert!(
            !rl.allow_join_attempt(a, at(0)),
            "the fourth attempt is refused even though none of the first three failed"
        );
    }

    #[test]
    fn zero_means_unlimited_and_is_not_an_error() {
        let rl = RateLimiter::new(RateLimitConfig {
            failed_joins_per_room_per_minute: 0,
            join_attempts_per_address_per_minute: 0,
            create_per_minute: 0,
        });
        let a = ip("127.0.0.1");
        for _ in 0..1000 {
            assert!(rl.allow_join_attempt(a, at(0)));
            assert!(!rl.failed_joins_exhausted(a, "any", at(0)));
            rl.record_join_failure(a, "any", at(0));
            assert!(rl.allow_create(a, at(0)));
        }
    }
}
