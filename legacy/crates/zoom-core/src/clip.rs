//! Clips: recorded meeting segments.
//!
//! `us.zoom.zclips` records a meeting to a clip library. This module models the
//! library entry; the recorded bytes themselves live in the store, addressed by
//! the clip id.

use zoom_json::Json;

use crate::error::CoreError;
use crate::id::{validate_display_name, ClipId, UserId, MeetingNumber};

/// Whether a clip is still recording or has been finalised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipState {
    Recording,
    Processing,
    Ready,
    Failed,
}

impl ClipState {
    pub fn as_str(self) -> &'static str {
        match self {
            ClipState::Recording => "recording",
            ClipState::Processing => "processing",
            ClipState::Ready => "ready",
            ClipState::Failed => "failed",
        }
    }

    pub fn parse(text: &str) -> Result<ClipState, CoreError> {
        match text {
            "recording" => Ok(ClipState::Recording),
            "processing" => Ok(ClipState::Processing),
            "ready" => Ok(ClipState::Ready),
            "failed" => Ok(ClipState::Failed),
            other => Err(CoreError::invalid(format!("unknown clip state `{other}`"))),
        }
    }
}

/// A recorded clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clip {
    pub id: ClipId,
    pub owner: UserId,
    pub meeting: Option<MeetingNumber>,
    pub title: String,
    pub state: ClipState,
    /// Recorded length, seconds.
    pub duration_seconds: u32,
    /// Recorded size, bytes.
    pub size_bytes: u64,
    pub created_at: i64,
    /// Set once transcription has run.
    pub transcript: Option<String>,
}

impl Clip {
    pub fn new(
        id: ClipId,
        owner: UserId,
        meeting: Option<MeetingNumber>,
        title: &str,
        created_at: i64,
    ) -> Result<Clip, CoreError> {
        Ok(Clip {
            id,
            owner,
            meeting,
            title: validate_display_name(title)?,
            state: ClipState::Recording,
            duration_seconds: 0,
            size_bytes: 0,
            created_at,
            transcript: None,
        })
    }

    /// Finish recording and move to `Processing`.
    pub fn finish_recording(
        &mut self,
        duration_seconds: u32,
        size_bytes: u64,
    ) -> Result<(), CoreError> {
        if self.state != ClipState::Recording {
            return Err(CoreError::conflict("the clip is not being recorded"));
        }
        self.state = ClipState::Processing;
        self.duration_seconds = duration_seconds;
        self.size_bytes = size_bytes;
        Ok(())
    }

    /// Mark processing complete (or failed).
    pub fn complete(&mut self) -> Result<(), CoreError> {
        if self.state != ClipState::Processing {
            return Err(CoreError::conflict("the clip is not processing"));
        }
        self.state = ClipState::Ready;
        Ok(())
    }

    pub fn attach_transcript(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.transcript = Some(text.to_string());
        }
    }

    pub fn is_ready(&self) -> bool {
        self.state == ClipState::Ready
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("id", self.id.to_json()),
            ("owner", self.owner.to_json()),
            ("meeting", self.meeting.map(|m| m.to_json()).unwrap_or(Json::Null)),
            ("title", Json::string(&self.title)),
            ("state", Json::string(self.state.as_str())),
            ("duration_seconds", Json::Int(self.duration_seconds as i64)),
            ("size_bytes", Json::Int(self.size_bytes as i64)),
            ("created_at", Json::Int(self.created_at)),
            ("transcript", self.transcript.clone().into()),
        ])
    }

    pub fn from_json(value: &Json) -> Result<Clip, CoreError> {
        let meeting = match value.get("meeting") {
            None | Some(Json::Null) => None,
            Some(v) => Some(MeetingNumber::from_json(v)?),
        };
        Ok(Clip {
            id: ClipId::from_json(value.field("id")?)?,
            owner: UserId::from_json(value.field("owner")?)?,
            meeting,
            title: validate_display_name(value.str_field("title")?)?,
            state: ClipState::parse(value.str_field("state")?)?,
            duration_seconds: value.u64_field("duration_seconds")? as u32,
            size_bytes: value.u64_field("size_bytes")?,
            created_at: value.i64_field("created_at")?,
            transcript: value.opt_str_field("transcript")?.map(str::to_string),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip() -> Clip {
        Clip::new(
            ClipId::parse("cl1").unwrap(),
            UserId::parse("u1").unwrap(),
            Some(MeetingNumber::new(123_456_789).unwrap()),
            "Weekly sync",
            0,
        )
        .unwrap()
    }

    #[test]
    fn recording_moves_through_processing_to_ready() {
        let mut c = clip();
        assert_eq!(c.state, ClipState::Recording);
        assert!(c.complete().is_err()); // cannot complete before finishing
        c.finish_recording(600, 12_345_678).unwrap();
        assert_eq!(c.state, ClipState::Processing);
        c.attach_transcript("We agreed to ship on Friday.");
        c.complete().unwrap();
        assert!(c.is_ready());
        assert!(c.complete().is_err());
    }

    #[test]
    fn json_round_trips() {
        let mut c = clip();
        c.finish_recording(60, 1000).unwrap();
        c.complete().unwrap();
        c.attach_transcript("hello");
        assert_eq!(Clip::from_json(&c.to_json()).unwrap(), c);
    }
}
