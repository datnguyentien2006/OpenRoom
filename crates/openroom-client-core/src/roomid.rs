//! The deployment's room-ID rules, mirrored on the client.
//!
//! The server is the authority (`openroom_domain::room::RoomId::parse`), and this
//! module is not a second policy: it takes the rules the deployment published
//! at `GET /api/mode` and applies *those* to what the user typed, so the form
//! can say "that is too short" while the field is still being edited instead of
//! after a round trip. The cases that need more than the published rules —
//! bidi controls, format characters — are rejection-for-clarity, not policy:
//! the server rejects them too, and a client that let them through would show
//! one ID while storing another.
//!
//! Kept deliberately in step with the server's parser. If the two ever
//! disagree, the server wins and the form was merely optimistic; the reverse
//! (client permissive, server lax) cannot happen because the server's check is
//! the one that seats the participant.

use std::fmt;

use openroom_proto::api::RoomIdRules;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

/// Why a typed room ID is not acceptable. Each variant carries the numbers the
/// UI needs, so a hint string can be built without re-deriving anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomIdError {
    Empty,
    TooShort {
        min: usize,
    },
    TooLong {
        max: usize,
    },
    /// A character that must never appear in an ID: whitespace, a control
    /// character, or an invisible formatter.
    BadCharacter(char),
    /// A Unicode bidi control — an ID that can render as a *different* ID.
    BidiControl,
    /// The deployment requires at least one letter, one digit and one special
    /// character.
    NeedsAllClasses,
}

impl RoomIdError {
    /// A stable key the UI maps to a localised message. Stable because the
    /// message tables live in the app, and a key that drifts breaks a string
    /// that no compiler checks.
    pub fn code(self) -> &'static str {
        match self {
            Self::Empty => "room_id.empty",
            Self::TooShort { .. } => "room_id.too_short",
            Self::TooLong { .. } => "room_id.too_long",
            Self::BadCharacter(_) => "room_id.bad_character",
            Self::BidiControl => "room_id.bidi_control",
            Self::NeedsAllClasses => "room_id.needs_all_classes",
        }
    }
}

impl fmt::Display for RoomIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("enter a meeting ID"),
            Self::TooShort { min } => write!(f, "at least {min} characters"),
            Self::TooLong { max } => write!(f, "at most {max} characters"),
            Self::BadCharacter(c) => write!(f, "{c:?} cannot be used in a meeting ID"),
            Self::BidiControl => f.write_str("invisible direction characters are not allowed"),
            Self::NeedsAllClasses => {
                f.write_str("use at least one letter, one digit and one special character")
            }
        }
    }
}

/// Validate and normalise a typed room ID against the deployment's rules.
///
/// Returns the NFC-normalised string, which is what the server will store: two
/// spellings of the same Vietnamese ID become one ID, and the caller shares the
/// normalised form in the QR and the copy button rather than the typed one.
pub fn parse_room_id(raw: &str, rules: &RoomIdRules) -> Result<String, RoomIdError> {
    let normalized: String = raw.nfc().collect();
    let chars: Vec<char> = normalized.chars().collect();
    if chars.is_empty() {
        return Err(RoomIdError::Empty);
    }
    if chars.len() < rules.min_len {
        return Err(RoomIdError::TooShort { min: rules.min_len });
    }
    if chars.len() > rules.max_len {
        return Err(RoomIdError::TooLong { max: rules.max_len });
    }

    let (mut has_letter, mut has_digit, mut has_other) = (false, false, false);
    for c in &chars {
        if is_bidi_control(*c) {
            return Err(RoomIdError::BidiControl);
        }
        if c.is_whitespace() || c.is_control() || is_format_char(*c) {
            return Err(RoomIdError::BadCharacter(*c));
        }
        if c.is_alphabetic() {
            has_letter = true;
        } else if c.is_numeric() {
            has_digit = true;
        } else {
            has_other = true;
        }
    }
    if rules.require_all_classes && !(has_letter && has_digit && has_other) {
        return Err(RoomIdError::NeedsAllClasses);
    }
    Ok(normalized)
}

/// The hint under the field, built from the published rules so it cannot
/// disagree with what the field enforces.
pub fn hint(rules: &RoomIdRules) -> String {
    let range = if rules.min_len == rules.max_len {
        format!("{}", rules.max_len)
    } else {
        format!("{}-{}", rules.min_len, rules.max_len)
    };
    if rules.require_all_classes {
        format!("{range} characters: letter, digit and symbol")
    } else {
        format!("{range} characters")
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_format_char(c: char) -> bool {
    get_general_category(c) == GeneralCategory::Format
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> RoomIdRules {
        RoomIdRules {
            min_len: 4,
            max_len: 8,
            require_all_classes: false,
        }
    }

    #[test]
    fn accepts_a_plain_id() {
        assert_eq!(parse_room_id("team-1", &rules()).unwrap(), "team-1");
    }

    #[test]
    fn lengths_are_characters_not_bytes() {
        // Four Vietnamese characters are 12 bytes in UTF-8. A byte-counting
        // check would accept "họp" (3 characters) and reject a legal 4-char ID.
        assert_eq!(parse_room_id("họpp", &rules()).unwrap(), "họpp");
        assert_eq!(
            parse_room_id("họp", &rules()),
            Err(RoomIdError::TooShort { min: 4 })
        );
    }

    #[test]
    fn normalises_to_nfc_before_measuring() {
        // "e" + combining acute is two code points, one character. NFC makes it
        // one, which is what the server stores and what the QR must encode.
        let decomposed = "e\u{301}abc"; // 5 chars before NFC, 4 after
        let out = parse_room_id(decomposed, &rules()).unwrap();
        assert_eq!(out.chars().count(), 4);
        assert_eq!(out, "\u{e9}abc");
    }

    #[test]
    fn rejects_invisible_and_spacing_characters() {
        assert_eq!(
            parse_room_id("ab cd", &rules()),
            Err(RoomIdError::BadCharacter(' '))
        );
        assert_eq!(
            parse_room_id("ab\u{200b}cd", &rules()),
            Err(RoomIdError::BadCharacter('\u{200b}'))
        );
        // A right-to-left override would let one ID display as another.
        assert_eq!(
            parse_room_id("ab\u{202e}cd", &rules()),
            Err(RoomIdError::BidiControl)
        );
    }

    #[test]
    fn all_classes_is_only_enforced_when_the_deployment_asks() {
        let lax = rules();
        assert!(parse_room_id("abcdef", &lax).is_ok());

        let strict = RoomIdRules {
            require_all_classes: true,
            ..lax
        };
        assert_eq!(
            parse_room_id("abcdef", &strict),
            Err(RoomIdError::NeedsAllClasses)
        );
        assert!(
            parse_room_id(
                "abc-def1",
                &RoomIdRules {
                    max_len: 8,
                    ..strict
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn the_hint_is_built_from_the_same_numbers() {
        assert_eq!(hint(&rules()), "4-8 characters");
        assert_eq!(
            hint(&RoomIdRules {
                require_all_classes: true,
                ..rules()
            }),
            "4-8 characters: letter, digit and symbol"
        );
    }

    #[test]
    fn every_error_has_a_distinct_key() {
        let all = [
            RoomIdError::Empty,
            RoomIdError::TooShort { min: 4 },
            RoomIdError::TooLong { max: 8 },
            RoomIdError::BadCharacter(' '),
            RoomIdError::BidiControl,
            RoomIdError::NeedsAllClasses,
        ];
        let mut keys: Vec<&str> = all.iter().map(|e| e.code()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), all.len());
    }
}
