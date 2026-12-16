//! Users and credentials.
//!
//! The domain stores passwords only as opaque PHC strings (argon2 hashes);
//! hashing and verification live in openroom-app, which owns the argon2
//! dependency. A `PasswordHash` cannot be accidentally printed or serialised:
//! `Debug` and `Display` are manually implemented to redact.

use std::fmt;

use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

use crate::room::{is_bidi_control, is_format_char};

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
    /// Rejects empty names and names past 64 grapheme clusters: a combining
    /// sequence is one character to the person who typed it, so the limit is
    /// counted the way a reader counts, not in scalars. 64 is a policy
    /// constant about identity, not an entitlement limit; entitlement numbers
    /// come from configuration (`entitle`).
    ///
    /// The stored form is NFC, so `Nguye\u{302}\u{303}n` and `Nguyễn` are one
    /// name in every list, log and store. Bidi controls and invisible format
    /// characters are refused exactly as room IDs refuse them: they let two
    /// different names render the same.
    pub fn new(s: impl Into<String>) -> Result<Self, InvalidName> {
        let s: String = s.into().nfc().collect();
        let len = s.graphemes(true).count();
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
        // Before the Cf check: a bidi override is Cf too, and the reason it is
        // refused is worth naming.
        if s.chars().any(is_bidi_control) {
            return Err(InvalidName::BidiControl);
        }
        if s.chars().any(is_format_char) {
            return Err(InvalidName::FormatChars);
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
    BidiControl,
    FormatChars,
}

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("display name must not be empty"),
            Self::TooLong => f.write_str("display name must be at most 64 characters"),
            Self::ControlChars => f.write_str("display name must not contain control characters"),
            Self::BidiControl => f.write_str("display name must not contain a bidi control"),
            Self::FormatChars => f.write_str("display name must not contain invisible characters"),
        }
    }
}

impl std::error::Error for InvalidName {}

/// An argon2 PHC-format hash. Construction is deliberately restricted: the
/// domain cannot make one, only carry one that openroom-app produced.
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordHash(String);

impl PasswordHash {
    /// Wraps an already-hashed PHC string. Callers are openroom-app's argon2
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
    fn the_composed_and_decomposed_forms_are_one_name() {
        let composed = DisplayName::new("Nguyễn Văn Ạ").unwrap();
        let decomposed = DisplayName::new("Nguye\u{302}\u{303}n Va\u{306}n A\u{323}").unwrap();
        assert_eq!(composed.as_str(), decomposed.as_str());
        assert_eq!(composed.as_str(), "Nguyễn Văn Ạ");
    }

    #[test]
    fn the_length_limit_counts_graphemes() {
        // One grapheme made of 41 scalars is one character, not 41. NFC folds
        // the first accent into "a", so compare against the normalised form.
        let combining = format!("a{}", "\u{301}".repeat(40));
        let stored = DisplayName::new(&combining).unwrap();
        assert_eq!(stored.as_str(), combining.nfc().collect::<String>());
        assert_eq!(stored.as_str().graphemes(true).count(), 1);
        assert!(DisplayName::new("a".repeat(65)).is_err());
    }

    #[test]
    fn invisible_formatting_is_refused() {
        assert_eq!(
            DisplayName::new("a\u{202E}b"),
            Err(InvalidName::BidiControl),
            "RLO: text after it renders reversed"
        );
        assert_eq!(
            DisplayName::new("a\u{200B}b"),
            Err(InvalidName::FormatChars),
            "zero width space"
        );
        assert_eq!(
            DisplayName::new("a\u{200D}b"),
            Err(InvalidName::FormatChars),
            "ZWJ: also the joiner in family emoji, refused by the same rule"
        );
        assert_eq!(
            DisplayName::new("a\u{FEFF}b"),
            Err(InvalidName::FormatChars),
            "BOM"
        );
        assert_eq!(DisplayName::new("a\nb"), Err(InvalidName::ControlChars));
    }

    #[test]
    fn password_hash_is_redacted() {
        let h = PasswordHash::from_phc("$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$digest");
        assert!(!format!("{h:?}").contains("argon2"));
        assert!(!format!("{h}").contains("argon2"));
    }
}
