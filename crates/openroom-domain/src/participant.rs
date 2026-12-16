//! Participant identity: a public id and a secret bearer token.
//!
//! The two halves are different things and are never interchangeable:
//!
//! * [`ParticipantId`] is **public**. It identifies a member in rosters, in
//!   events, and as the target of a moderation action ("mute *this* person").
//!   Everyone in the room sees it, so it must not prove anything.
//! * [`ParticipantToken`] is **secret**. It is the credential a participant
//!   presents to act as themselves. It is never broadcast, never put in a URL,
//!   and never logged.
//!
//! A single value could not do both jobs: the moment the identifier that
//! names you in the roster is also the credential that proves you, every other
//! member of the room holds your password. So the room stores the *digest* of
//! the token ([`TokenHash`]) and nothing else, which is also why there is no
//! separate token store to keep in sync with the members: the members are the
//! store.
//!
//! Comparison of token digests is constant time (`subtle`). A room may hold
//! hundreds of them and compare on every request; a timing signal over a
//! 256-bit digest is not the realistic way in, but the comparison is the one
//! piece of this module where "obviously fine" is not good enough.

use std::fmt;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// The public half of a participant's identity: what the roster shows and what
/// a moderator names as the target of an action.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct ParticipantId(String);

impl ParticipantId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ParticipantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A bearer secret. Construction validates the transport shape; `Debug` and
/// `Display` redact, and the type deliberately does not implement `Serialize`
/// so a token cannot reach a response body, a store or a log record by
/// accident.
#[derive(Clone)]
pub struct ParticipantToken(String);

impl ParticipantToken {
    /// 16 characters is 128 bits at the 32-character hex encoding the server
    /// mints; refusing anything shorter keeps a caller from inventing a
    /// guessable credential.
    pub const MIN_LEN: usize = 16;
    pub const MAX_LEN: usize = 128;

    /// Accepts a token that can travel as a value of the `Sec-WebSocket-
    /// Protocol` header (RFC 6455's `token` production) — the WebSocket
    /// transport carries it in a subprotocol name, so the alphabet is a
    /// transport constraint and belongs here rather than in the adapter.
    pub fn new(raw: impl Into<String>) -> Result<Self, InvalidToken> {
        let raw = raw.into();
        if raw.len() < Self::MIN_LEN {
            return Err(InvalidToken::TooShort { min: Self::MIN_LEN });
        }
        if raw.len() > Self::MAX_LEN {
            return Err(InvalidToken::TooLong { max: Self::MAX_LEN });
        }
        if let Some(c) = raw.chars().find(|c| !is_ws_token_char(*c)) {
            return Err(InvalidToken::BadCharacter(c));
        }
        Ok(Self(raw))
    }

    /// The plaintext. The name is the point: every call site is a place a
    /// credential leaves the server, and they should be countable in review.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// What the room stores in place of the token.
    pub fn hash(&self) -> TokenHash {
        TokenHash::of(self)
    }
}

impl fmt::Debug for ParticipantToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ParticipantToken(<redacted>)")
    }
}

impl fmt::Display for ParticipantToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// SHA-256 of a [`ParticipantToken`]. This is the only form of a credential
/// that exists in room state, in the lock-free snapshot or in the store.
///
/// `Hash` is derived and `PartialEq` is manual (constant time), which the lint
/// that watches for that pair rightly dislikes in general: a manual `Eq` can
/// disagree with the derived hasher. Here both are over the same 32 bytes, so
/// equal digests hash equally by construction.
#[allow(clippy::derived_hash_with_manual_eq)]
#[derive(Clone, Copy, Hash)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    pub fn of(token: &ParticipantToken) -> Self {
        let digest = Sha256::digest(token.expose().as_bytes());
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        Self(out)
    }

    /// The stored form (64 lowercase hex characters).
    pub fn to_hex(&self) -> String {
        let mut s = String::with_capacity(64);
        for b in self.0 {
            s.push(char::from_digit((b >> 4) as u32, 16).expect("nibble"));
            s.push(char::from_digit((b & 0x0f) as u32, 16).expect("nibble"));
        }
        s
    }

    pub fn from_hex(hex: &str) -> Result<Self, InvalidToken> {
        if hex.len() != 64 {
            return Err(InvalidToken::BadHex);
        }
        let mut out = [0u8; 32];
        let bytes = hex.as_bytes();
        for (i, byte) in out.iter_mut().enumerate() {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            *byte = (hi << 4) | lo;
        }
        Ok(Self(out))
    }
}

impl PartialEq for TokenHash {
    fn eq(&self, other: &Self) -> bool {
        // Constant time. A digest is not the credential, but the comparison is
        // the one operation an attacker controls the number of, so it does not
        // get to be a timing oracle either.
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Eq for TokenHash {}

impl fmt::Debug for TokenHash {
    /// The digest is not the credential — it is what the store already holds —
    /// so printing it is safe and makes a store or a failing test readable.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TokenHash({})", self.to_hex())
    }
}

fn hex_nibble(b: u8) -> Result<u8, InvalidToken> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(InvalidToken::BadHex),
    }
}

/// RFC 6455 `token` characters: ALPHA / DIGIT / `!#$%&'*+-.^_`|~`.
fn is_ws_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
        )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidToken {
    TooShort { min: usize },
    TooLong { max: usize },
    BadCharacter(char),
    BadHex,
}

impl fmt::Display for InvalidToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { min } => write!(f, "token must be at least {min} characters"),
            Self::TooLong { max } => write!(f, "token must be at most {max} characters"),
            Self::BadCharacter(_) => f.write_str(
                "token may contain only letters, digits and !#$%&'*+-.^_`|~ (RFC 6455 token characters)",
            ),
            Self::BadHex => f.write_str("not a SHA-256 digest in hex"),
        }
    }
}

impl std::error::Error for InvalidToken {}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(s: &str) -> ParticipantToken {
        ParticipantToken::new(s).expect("valid token")
    }

    #[test]
    fn the_digest_is_sha256_of_the_token_and_round_trips_through_hex() {
        let t = tok("0123456789abcdef");
        let h = t.hash();
        assert_eq!(h, TokenHash::of(&t));
        assert_eq!(TokenHash::from_hex(&h.to_hex()).unwrap(), h);
        // Known answer: SHA-256("0123456789abcdef"), computed outside the
        // code under test (PowerShell's SHA256 over the same bytes).
        assert_eq!(
            h.to_hex(),
            "9f9f5111f7b27a781f1f1ddde5ebc2dd2b796bfc7365c9c28b548e564176929f"
        );
    }

    #[test]
    fn a_token_is_redacted_everywhere_it_could_be_printed() {
        let t = tok("supersecret-token-0123");
        assert!(!format!("{t:?}").contains("supersecret"));
        assert!(!format!("{t}").contains("supersecret"));
        assert_eq!(format!("{t}"), "<redacted>");
    }

    #[test]
    fn the_alphabet_is_the_websocket_token_production() {
        // Hex (what the server mints) and the punctuation a subprotocol name
        // may contain are accepted.
        assert!(ParticipantToken::new("a".repeat(16)).is_ok());
        assert!(ParticipantToken::new("0123456789abcdef").is_ok());
        assert!(ParticipantToken::new("abc!def#ghi$jkl%").is_ok());
        // A subprotocol name may not contain these.
        for bad in ["a b", "a\tb", "a,b", "a=b", "a\"b", "a\\b", "a/b"] {
            assert!(
                ParticipantToken::new(format!("{bad}0123456789")).is_err(),
                "{bad:?} must be refused"
            );
        }
        assert!(ParticipantToken::new("short").is_err());
        assert!(ParticipantToken::new("a".repeat(129)).is_err());
    }

    #[test]
    fn digests_differ_for_different_tokens_and_compare_constant_time() {
        let a = tok("aaaaaaaaaaaaaaaa");
        let b = tok("aaaaaaaaaaaaaaab");
        assert_ne!(a.hash(), b.hash());
        assert_eq!(a.hash(), a.hash());
    }

    #[test]
    fn a_bad_hex_digest_is_refused() {
        assert!(TokenHash::from_hex("00").is_err());
        assert!(TokenHash::from_hex(&"g".repeat(64)).is_err());
        assert_eq!(
            TokenHash::from_hex(&"0".repeat(64)).unwrap().to_hex(),
            "0".repeat(64)
        );
    }
}
