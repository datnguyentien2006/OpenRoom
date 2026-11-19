//! A credential that cannot leak by accident.
//!
//! The participant token is the one secret the client holds: it is minted at
//! join, presented on every later request, and it is enough to act as that
//! participant. Two failure modes are worth designing against, and both are
//! type-shaped rather than discipline-shaped:
//!
//! 1. **It ends up in a log line.** `{:?}` on a struct containing a `String`
//!    prints the string; a `tracing` event, a panic message or an error report
//!    is then a disclosure. [`Secret`]'s `Debug` prints `Secret(<redacted>)`.
//! 2. **It ends up in a serialised payload.** A `Serialize` impl would let the
//!    token travel into a session file, a crash dump, or the URL of an error
//!    report. [`Secret`] implements none.
//!
//! Reading the value is a named act ([`Secret::expose`]) so a reviewer can
//! grep for it and see every site that touches the bytes.

use std::fmt;

/// A string that must not be printed. Not `Clone` on purpose: a copy is a
/// second place to leak from, and the client only ever needs one owner.
#[derive(PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The bytes. Every call is a decision to hand the credential to something
    /// that will put it on the wire — nothing else should call this.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// An empty credential is not a credential. Used on the join path where a
    /// server response could be missing its token field.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Redacted, and visibly so: a log line that reads `Secret(<redacted>)` tells a
/// reader the token was there without telling them what it was.
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_does_not_contain_the_value() {
        let s = Secret::new("tok_live_9f3a");
        let shown = format!("{s:?}");
        assert!(!shown.contains("9f3a"), "{shown}");
        assert_eq!(shown, "Secret(<redacted>)");
    }

    #[test]
    fn a_struct_holding_one_also_redacts_it() {
        // The realistic leak is a derived Debug on an enclosing struct, not a
        // bare format! of the value.
        #[derive(Debug)]
        #[allow(dead_code)] // both fields are read through Debug, which dead-code analysis ignores
        struct Session {
            room_id: String,
            token: Secret,
        }
        let shown = format!(
            "{:?}",
            Session {
                room_id: "abc-123".into(),
                token: Secret::new("tok_live_9f3a"),
            }
        );
        assert!(shown.contains("abc-123"));
        assert!(!shown.contains("9f3a"), "{shown}");
    }

    #[test]
    fn the_value_is_readable_only_through_expose() {
        let s = Secret::new("abc");
        assert_eq!(s.expose(), "abc");
        assert!(!s.is_empty());
        assert!(Secret::new("").is_empty());
    }
}
