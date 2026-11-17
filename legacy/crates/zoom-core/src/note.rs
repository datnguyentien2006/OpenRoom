//! Notes.
//!
//! `us.zoom.corekit` carries the notes feature. A note is a short text record
//! owned by one user and optionally attached to a meeting, with an edit time so
//! the client can show "edited".

use zoom_json::Json;

use crate::error::CoreError;
use crate::id::{validate_chat_body, MeetingNumber, NoteId, UserId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub id: NoteId,
    pub owner: UserId,
    /// The meeting this note was taken in, when applicable.
    pub meeting: Option<MeetingNumber>,
    pub body: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Note {
    pub fn new(
        id: NoteId,
        owner: UserId,
        meeting: Option<MeetingNumber>,
        body: &str,
        now: i64,
    ) -> Result<Note, CoreError> {
        Ok(Note {
            id,
            owner,
            meeting,
            body: validate_chat_body(body)?,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn edit(&mut self, body: &str, now: i64) -> Result<(), CoreError> {
        self.body = validate_chat_body(body)?;
        self.updated_at = now;
        Ok(())
    }

    pub fn was_edited(&self) -> bool {
        self.updated_at > self.created_at
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("id", self.id.to_json()),
            ("owner", self.owner.to_json()),
            ("meeting", self.meeting.map(|m| m.to_json()).unwrap_or(Json::Null)),
            ("body", Json::string(&self.body)),
            ("created_at", Json::Int(self.created_at)),
            ("updated_at", Json::Int(self.updated_at)),
        ])
    }

    pub fn from_json(value: &Json) -> Result<Note, CoreError> {
        let meeting = match value.get("meeting") {
            None | Some(Json::Null) => None,
            Some(v) => Some(MeetingNumber::from_json(v)?),
        };
        Ok(Note {
            id: NoteId::from_json(value.field("id")?)?,
            owner: UserId::from_json(value.field("owner")?)?,
            meeting,
            body: validate_chat_body(value.str_field("body")?)?,
            created_at: value.i64_field("created_at")?,
            updated_at: value.i64_field("updated_at")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_marks_the_note_and_validates() {
        let mut n = Note::new(
            NoteId::parse("n1").unwrap(),
            UserId::parse("u1").unwrap(),
            Some(MeetingNumber::new(123_456_789).unwrap()),
            "remember this",
            10,
        )
        .unwrap();
        assert!(!n.was_edited());
        n.edit("remember this too", 20).unwrap();
        assert!(n.was_edited());
        assert!(n.edit("   ", 30).is_err());
        assert_eq!(Note::from_json(&n.to_json()).unwrap(), n);
    }

    #[test]
    fn a_note_without_a_meeting_round_trips() {
        let n = Note::new(
            NoteId::parse("n2").unwrap(),
            UserId::parse("u1").unwrap(),
            None,
            "standalone",
            1,
        )
        .unwrap();
        assert_eq!(Note::from_json(&n.to_json()).unwrap(), n);
    }
}
