//! Users and credentials.
//!
//! The domain stores passwords only as opaque PHC strings (argon2 hashes);
//! hashing and verification live in zoom-app, which owns the argon2
//! dependency. A `PasswordHash` cannot be accidentally printed or serialised:
//! `Debug` and `Display` are manually implemented to redact.

use std::fmt;

/// A user's login identity. Opaque string, assigned by the account store.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct UserId(String);

impl UserId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A display name shown to other participants. Length-checked here, in the
/// domain, because every adapter would otherwise have to remember to.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct DisplayName(String);

impl DisplayName {
    /// Rejects empty names and names past 64 characters (bytes of the scalar
    /// value — the UI may render fewer glyphs, but no name is *more* than
    /// this). 64 is a policy constant about identity, not an entitlement
    /// limit; entitlement numbers come from configuration (`entitle`).
    pub fn new(s: impl Into<String>) -> Result<Self, InvalidName> {
        let s = s.into();
        let len = s.chars().count();
        if len == 0 {
            return Err(InvalidName::Empty);
        }
        if len > 64 {
            return Err(InvalidName::TooLong);
        }
        // Control characters have no business in a name and make logs and the
        // gallery lie.
        if s.chars().any(|c| c.is_control()) {
            return Err(InvalidName::ControlChars);
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidName {
    Empty,
    TooLong,
    ControlChars,
}

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("display name must not be empty"),
            Self::TooLong => f.write_str("display name must be at most 64 characters"),
            Self::ControlChars => f.write_str("display name must not contain control characters"),
        }
    }
}

impl std::error::Error for InvalidName {}

/// An argon2 PHC-format hash. Construction is deliberately restricted: the
/// domain cannot make one, only carry one that zoom-app produced.
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordHash(String);

impl PasswordHash {
    /// Wraps an already-hashed PHC string. Callers are zoom-app's argon2
    /// wrapper only.
    pub fn from_phc(phc: impl Into<String>) -> Self {
        Self(phc.into())
    }

    pub fn phc(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasswordHash(<redacted>)")
    }
}

impl fmt::Display for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// An account: identity, profile, and the credential used to log in.
#[derive(Clone, Debug)]
pub struct Account {
    pub id: UserId,
    pub name: DisplayName,
    pub password: PasswordHash,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_boundaries() {
        assert!(DisplayName::new("").is_err());
        assert!(DisplayName::new("a".repeat(64).as_str()).is_ok());
        assert!(DisplayName::new("a".repeat(65).as_str()).is_err());
        assert!(DisplayName::new("ok name ✅").is_ok());
        assert!(DisplayName::new("bad\u{0}name").is_err());
    }

    #[test]
    fn password_hash_is_redacted() {
        let h = PasswordHash::from_phc("$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$digest");
        assert!(!format!("{h:?}").contains("argon2"));
        assert!(!format!("{h}").contains("argon2"));
    }
}
