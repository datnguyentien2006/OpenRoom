//! Per-address admission limits for the two endpoints that mint state.
//!
//! `POST /api/rooms` creates a room and `POST /api/rooms/{id}/join` checks a
//! room password. Both are cheap for us and valuable to an attacker: the first
//! fills the process with rooms, the second is a password oracle once the room
//! ID is known (and IDs are short). The uniform refusal in `api.rs` stops the
//! join form from telling "no such room" from "wrong password"; this stops it
//! from being *tried* a hundred thousand times.
//!
//! The window is a fixed minute, per address, in memory. It is deliberately the
//! smallest thing that works: one map, one counter per address, reset when the
//! minute changes. A restart forgets it, which is correct — a restart is not a
//! way to gain attempts in any useful sense, and the alternative is state to
//! persist for a defence that is not an accounting ledger.
//!
//! What it is not: a global defence. Addresses behind one NAT share a bucket,
//! and a botnet has more addresses than we have buckets. Anything more
//! elaborate belongs in `docs/before-public.md` (a real edge, not this loop).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// Both limits, in attempts per minute per address. Zero means "no limit" and
/// is a deliberate configuration, not an accident.
#[derive(Clone, Copy, Debug)]
pub struct RateLimitConfig {
    pub join_per_minute: u32,
    pub create_per_minute: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        // A person who mistypes a password does not need thirty attempts; a
        // room full of people behind one NAT does not need more creates than
        // ten a minute.
        Self {
            join_per_minute: 30,
            create_per_minute: 10,
        }
    }
}

pub struct RateLimiter {
    join: Window,
    create: Window,
}

impl RateLimiter {
    pub fn new(cfg: RateLimitConfig) -> Self {
        Self {
            join: Window::new(cfg.join_per_minute),
            create: Window::new(cfg.create_per_minute),
        }
    }

    /// Count one join attempt from `ip`. `false` = over the limit.
    pub fn allow_join(&self, ip: IpAddr, now: SystemTime) -> bool {
        self.join.allow(ip, now)
    }

    /// Count one room creation from `ip`. `false` = over the limit.
    pub fn allow_create(&self, ip: IpAddr, now: SystemTime) -> bool {
        self.create.allow(ip, now)
    }
}

struct Window {
    limit: u32,
    seen: Mutex<HashMap<IpAddr, Bucket>>,
}

struct Bucket {
    minute: u64,
    count: u32,
}

impl Window {
    fn new(limit: u32) -> Self {
        Self {
            limit,
            seen: Mutex::new(HashMap::new()),
        }
    }

    fn allow(&self, ip: IpAddr, now: SystemTime) -> bool {
        if self.limit == 0 {
            return true;
        }
        let minute = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs()
            / 60;
        let mut seen = self.seen.lock().unwrap();
        // Drop last minute's buckets: without this the map is a list of every
        // address that has ever tried, for the life of the process.
        if seen.len() > 1024 {
            seen.retain(|_, b| b.minute == minute);
        }
        let bucket = seen.entry(ip).or_insert(Bucket { minute, count: 0 });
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

    #[test]
    fn a_bucket_admits_its_limit_then_refuses_until_the_next_minute() {
        let rl = RateLimiter::new(RateLimitConfig {
            join_per_minute: 2,
            create_per_minute: 1,
        });
        let ip: IpAddr = "203.0.113.7".parse().unwrap();

        assert!(rl.allow_join(ip, at(120)));
        assert!(rl.allow_join(ip, at(121)));
        assert!(!rl.allow_join(ip, at(159)), "third attempt in the minute");
        // The next minute is a fresh bucket, not a refund: the two attempts it
        // allows are new ones, and the third in that minute is refused.
        assert!(rl.allow_join(ip, at(180)));
        assert!(rl.allow_join(ip, at(181)));
        assert!(!rl.allow_join(ip, at(182)));
    }

    #[test]
    fn addresses_and_endpoints_count_separately() {
        let rl = RateLimiter::new(RateLimitConfig {
            join_per_minute: 1,
            create_per_minute: 1,
        });
        let a: IpAddr = "127.0.0.1".parse().unwrap();
        let b: IpAddr = "127.0.0.2".parse().unwrap();
        assert!(rl.allow_join(a, at(0)));
        assert!(!rl.allow_join(a, at(0)));
        assert!(
            rl.allow_join(b, at(0)),
            "another address has its own bucket"
        );
        assert!(rl.allow_create(a, at(0)), "joins do not spend creates");
        assert!(!rl.allow_create(a, at(0)));
    }

    #[test]
    fn zero_means_unlimited_and_is_not_an_error() {
        let rl = RateLimiter::new(RateLimitConfig {
            join_per_minute: 0,
            create_per_minute: 0,
        });
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        for _ in 0..1000 {
            assert!(rl.allow_join(ip, at(0)));
            assert!(rl.allow_create(ip, at(0)));
        }
    }
}
