//! Sessions: what a logged-in browser holds.
//!
//! A session is a bearer credential, so the token must be unguessable
//! (256 bits from the OS CSPRNG — openroom-app creates it) and the session must
//! die at its expiry time. Expiry checking is a domain rule: `expired` is the
//! only way anything decides liveness, and it takes "now" as a parameter so
//! the rule is testable and clock-free.

use std::time::{Duration, SystemTime};

use crate::user::UserId;

/// A bearer token. Creation is restricted to openroom-app (which draws it from
/// the OS CSPRNG); the rest of the system can only carry and compare.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SessionToken(String);

impl SessionToken {
    /// Wraps a token produced by the CSPRNG in openroom-app. Not constructible
    /// from user input — parsed tokens come back as plain strings and are
    /// looked up, never compared against a locally-constructed token.
    pub fn from_random(hex: impl Into<String>) -> Self {
        Self(hex.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Full token in a log is a credential leak; show enough to correlate.
        f.write_str("SessionToken(<redacted>)")
    }
}

#[derive(Clone, Debug)]
pub struct Session {
    pub token: SessionToken,
    pub user: UserId,
    pub expires_at: SystemTime,
}

impl Session {
    /// How long from creation to expiry is a policy of the deployment (it
    /// configures the auth service); the domain only stores the result.
    pub fn new(token: SessionToken, user: UserId, now: SystemTime, ttl: Duration) -> Self {
        Self {
            token,
            user,
            expires_at: now + ttl,
        }
    }

    /// The single liveness rule. `now` is injected so tests never sleep.
    pub fn expired(&self, now: SystemTime) -> bool {
        now >= self.expires_at
    }

    /// Seconds left, or 0 if expired (for cookie max-age).
    pub fn ttl_left(&self, now: SystemTime) -> Duration {
        self.expires_at
            .duration_since(now)
            .unwrap_or(Duration::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn expiry_is_exact_and_injective() {
        let s = Session::new(
            SessionToken::from_random("ab"),
            UserId::new("u"),
            t(1000),
            Duration::from_secs(60),
        );
        assert!(!s.expired(t(1000)));
        assert!(!s.expired(t(1059)));
        // "now >= expiry": the session is dead at its expiry second, not after
        // it — never trust a boundary with a longer life than configured.
        assert!(s.expired(t(1060)));
        assert!(s.expired(t(2000)));
        assert_eq!(s.ttl_left(t(1030)), Duration::from_secs(30));
        assert_eq!(s.ttl_left(t(2000)), Duration::ZERO);
    }

    #[test]
    fn token_debug_redacts() {
        let tok = SessionToken::from_random("deadbeefdeadbeef");
        assert_eq!(format!("{tok:?}"), "SessionToken(<redacted>)");
    }
}
