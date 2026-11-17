//! The on-disk format: the whole store as one JSON document.
//!
//! A single document is simple to reason about and easy to diff, and the store
//! is small enough that rewriting it whole on each save is the right trade. The
//! file carries a format tag and a version so a future change can be detected
//! instead of silently misread.

use std::collections::BTreeMap;
use std::path::Path;

use zoom_core::call::Call;
use zoom_core::chat::ChatMessage;
use zoom_core::clip::Clip;
use zoom_core::error::{CoreError, CoreResult};
use zoom_core::id::MeetingNumber;
use zoom_core::meeting::Meeting;
use zoom_core::note::Note;
use zoom_core::participant::Participant;
use zoom_core::user::User;
use zoom_json::Json;

use crate::store::Store;

const FORMAT: &str = "zoom-rust-store";
const VERSION: i64 = 1;

impl Store {
    /// Encode the whole store as one JSON document.
    pub fn to_json(&self) -> Json {
        let (users, meetings, rosters, chat, calls, notes, clips) = self.parts();
        Json::object([
            ("format", Json::string(FORMAT)),
            ("version", Json::Int(VERSION)),
            (
                "users",
                Json::Array(users.values().map(User::to_json).collect()),
            ),
            (
                "meetings",
                Json::Array(meetings.values().map(Meeting::to_json).collect()),
            ),
            (
                "rosters",
                Json::Array(
                    rosters
                        .iter()
                        .map(|(number, participants)| {
                            Json::object([
                                ("number", number.to_json()),
                                (
                                    "participants",
                                    Json::Array(
                                        participants.iter().map(Participant::to_json).collect(),
                                    ),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "chat",
                Json::Array(
                    chat.iter()
                        .map(|(number, messages)| {
                            Json::object([
                                ("number", number.to_json()),
                                (
                                    "messages",
                                    Json::Array(messages.iter().map(ChatMessage::to_json).collect()),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "calls",
                Json::Array(calls.values().map(Call::to_json).collect()),
            ),
            (
                "notes",
                Json::Array(notes.values().map(Note::to_json).collect()),
            ),
            (
                "clips",
                Json::Array(clips.values().map(Clip::to_json).collect()),
            ),
        ])
    }

    pub fn from_json(value: &Json) -> CoreResult<Store> {
        if value.opt_str_field("format")? != Some(FORMAT) {
            return Err(CoreError::invalid("not a Zoom-Rust store document"));
        }
        let version = value.i64_field("version")?;
        if version != VERSION {
            return Err(CoreError::invalid(format!(
                "unsupported store version {version}"
            )));
        }

        let mut users = BTreeMap::new();
        for entry in value.array_field("users")? {
            let user = User::from_json(entry)?;
            users.insert(user.id.clone(), user);
        }

        let mut meetings = BTreeMap::new();
        for entry in value.array_field("meetings")? {
            let meeting = Meeting::from_json(entry)?;
            meetings.insert(meeting.number, meeting);
        }

        let mut rosters: BTreeMap<MeetingNumber, Vec<Participant>> = BTreeMap::new();
        for entry in value.array_field("rosters")? {
            let number = MeetingNumber::from_json(entry.field("number")?)?;
            let mut participants = Vec::new();
            for p in entry.array_field("participants")? {
                participants.push(Participant::from_json(p)?);
            }
            rosters.insert(number, participants);
        }

        let mut chat: BTreeMap<MeetingNumber, Vec<ChatMessage>> = BTreeMap::new();
        for entry in value.array_field("chat")? {
            let number = MeetingNumber::from_json(entry.field("number")?)?;
            let mut messages = Vec::new();
            for m in entry.array_field("messages")? {
                messages.push(ChatMessage::from_json(m)?);
            }
            chat.insert(number, messages);
        }

        let mut calls = BTreeMap::new();
        for entry in value.array_field("calls")? {
            let call = Call::from_json(entry)?;
            calls.insert(call.id.clone(), call);
        }

        let mut notes = BTreeMap::new();
        for entry in value.array_field("notes")? {
            let note = Note::from_json(entry)?;
            notes.insert(note.id.clone(), note);
        }

        let mut clips = BTreeMap::new();
        for entry in value.array_field("clips")? {
            let clip = Clip::from_json(entry)?;
            clips.insert(clip.id.clone(), clip);
        }

        Store::from_parts(users, meetings, rosters, chat, calls, notes, clips)
    }

    /// Write the store to `path`, creating parent directories as needed.
    pub fn save_to(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(path, self.to_json().to_string())
    }

    /// Read a store from `path`. A missing file is an empty store, so a first
    /// run starts cleanly; a corrupt file is an error, so it is never silently
    /// discarded.
    pub fn load_from(path: impl AsRef<Path>) -> std::io::Result<Store> {
        let path = path.as_ref();
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let value = Json::parse(&text)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
                Store::from_json(&value)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::new()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zoom_core::chat::{ChatMessage, ChatTarget};
    use zoom_core::id::{MeetingNumber, MessageId, UserId};
    use zoom_core::meeting::{MeetingOptions, ScheduleKind};
    use zoom_core::participant::{MeetingRole, Participant};
    use zoom_core::user::Role;

    fn populated() -> Store {
        let mut s = Store::new();
        let uid = UserId::parse("u1").unwrap();
        let user = User::new(
            uid.clone(),
            "ann@example.com",
            "Ann",
            "pbkdf2-sha256$1$aa$bb".into(),
            MeetingNumber::new(123_456_789).unwrap(),
            Role::Member,
            1_000,
        )
        .unwrap();
        s.insert_user(user).unwrap();

        let meeting = Meeting::new(
            MeetingNumber::new(123_456_789).unwrap(),
            uid.clone(),
            "Standup",
            Some("abcd"),
            ScheduleKind::Instant,
            MeetingOptions::default(),
            0,
            30,
            1_000,
        )
        .unwrap();
        s.insert_meeting(meeting).unwrap();
        s.push_participant(
            MeetingNumber::new(123_456_789).unwrap(),
            Participant::new(Some(uid.clone()), "Ann", MeetingRole::Host).unwrap(),
        )
        .unwrap();
        s.push_message(
            ChatMessage::new(
                MessageId::parse("m1").unwrap(),
                MeetingNumber::new(123_456_789).unwrap(),
                uid,
                "Ann",
                ChatTarget::Everyone,
                "hello",
                2_000,
            )
            .unwrap(),
        )
        .unwrap();
        s
    }

    #[test]
    fn the_document_round_trips() {
        let store = populated();
        let json = store.to_json();
        assert_eq!(json.str_field("format").unwrap(), "zoom-rust-store");
        let back = Store::from_json(&json).unwrap();
        assert_eq!(back.to_json().to_string(), json.to_string());
    }

    #[test]
    fn a_wrong_format_or_version_is_refused() {
        let mut json = populated().to_json();
        json = match json {
            Json::Object(mut pairs) => {
                pairs.retain(|(k, _)| k != "format");
                pairs.push(("format".into(), Json::string("something-else")));
                Json::Object(pairs)
            }
            other => other,
        };
        assert!(Store::from_json(&json).is_err());

        let json = populated().to_json();
        let bumped = match json {
            Json::Object(mut pairs) => {
                pairs.retain(|(k, _)| k != "version");
                pairs.push(("version".into(), Json::Int(99)));
                Json::Object(pairs)
            }
            other => other,
        };
        assert!(Store::from_json(&bumped).is_err());
    }

    #[test]
    fn saving_and_loading_a_file_round_trips() {
        let dir = std::env::temp_dir().join(format!("zoom-store-test-{}", std::process::id()));
        let path = dir.join("store.json");
        let store = populated();
        store.save_to(&path).unwrap();
        let back = Store::load_from(&path).unwrap();
        assert_eq!(back.to_json().to_string(), store.to_json().to_string());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_file_loads_as_empty() {
        let path = std::env::temp_dir().join("zoom-store-definitely-missing-xyz.json");
        std::fs::remove_file(&path).ok();
        let store = Store::load_from(&path).unwrap();
        assert!(store.is_empty());
    }
}
