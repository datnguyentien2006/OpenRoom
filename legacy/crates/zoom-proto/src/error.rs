//! Protocol errors: malformed frames, unknown methods and remote failures.

use std::fmt;

use zoom_json::JsonError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    /// A frame could not be decoded.
    Decode(String),
    /// The method name is not in the table.
    UnknownMethod(String),
    /// The server refused the call; mirrors the domain error code.
    Remote { code: String, message: String },
}

impl ProtoError {
    pub fn decode(message: impl Into<String>) -> ProtoError {
        ProtoError::Decode(message.into())
    }

    pub fn remote(code: impl Into<String>, message: impl Into<String>) -> ProtoError {
        ProtoError::Remote {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn code(&self) -> &str {
        match self {
            ProtoError::Decode(_) => "decode",
            ProtoError::UnknownMethod(_) => "unknown_method",
            ProtoError::Remote { code, .. } => code,
        }
    }

    /// The human-readable message, without the code prefix that `Display` adds.
    pub fn message(&self) -> String {
        match self {
            ProtoError::Decode(m) | ProtoError::Remote { message: m, .. } => m.clone(),
            ProtoError::UnknownMethod(m) => format!("unknown method `{m}`"),
        }
    }

    pub fn to_json(&self) -> zoom_json::Json {
        zoom_json::Json::object([
            ("code", zoom_json::Json::string(self.code())),
            ("message", zoom_json::Json::string(self.message())),
        ])
    }
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtoError::Decode(m) => write!(f, "malformed frame: {m}"),
            ProtoError::UnknownMethod(m) => write!(f, "unknown method `{m}`"),
            ProtoError::Remote { code, message } => write!(f, "{code}: {message}"),
        }
    }
}

impl std::error::Error for ProtoError {}

impl From<JsonError> for ProtoError {
    fn from(err: JsonError) -> ProtoError {
        ProtoError::Decode(err.to_string())
    }
}

impl From<zoom_core::CoreError> for ProtoError {
    fn from(err: zoom_core::CoreError) -> ProtoError {
        ProtoError::Decode(err.to_string())
    }
}
