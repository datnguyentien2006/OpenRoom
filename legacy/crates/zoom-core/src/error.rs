//! The error type shared by every domain rule.
//!
//! The variants map onto the outcomes a client has to distinguish: the request
//! was malformed, the thing asked for does not exist, it exists but the caller
//! may not touch it, or the request conflicts with current state (a meeting that
//! has already ended, a number already in use).

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    /// The request was structurally or semantically invalid.
    Invalid(String),
    /// The referenced entity does not exist.
    NotFound(String),
    /// The caller is not permitted to perform the operation.
    Forbidden(String),
    /// The operation conflicts with current state.
    Conflict(String),
}

impl CoreError {
    pub fn invalid(message: impl Into<String>) -> CoreError {
        CoreError::Invalid(message.into())
    }

    pub fn not_found(message: impl Into<String>) -> CoreError {
        CoreError::NotFound(message.into())
    }

    pub fn forbidden(message: impl Into<String>) -> CoreError {
        CoreError::Forbidden(message.into())
    }

    pub fn conflict(message: impl Into<String>) -> CoreError {
        CoreError::Conflict(message.into())
    }

    /// A short machine-readable tag, used as the wire `code`.
    pub fn code(&self) -> &'static str {
        match self {
            CoreError::Invalid(_) => "invalid",
            CoreError::NotFound(_) => "not_found",
            CoreError::Forbidden(_) => "forbidden",
            CoreError::Conflict(_) => "conflict",
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::Invalid(m)
            | CoreError::NotFound(m)
            | CoreError::Forbidden(m)
            | CoreError::Conflict(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for CoreError {}

impl From<zoom_json::JsonError> for CoreError {
    fn from(err: zoom_json::JsonError) -> CoreError {
        CoreError::Invalid(format!("malformed JSON value: {err}"))
    }
}

/// The domain-layer result alias.
pub type CoreResult<T> = Result<T, CoreError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_messages_are_stable() {
        let e = CoreError::not_found("no such meeting");
        assert_eq!(e.code(), "not_found");
        assert_eq!(e.to_string(), "no such meeting");
    }
}
