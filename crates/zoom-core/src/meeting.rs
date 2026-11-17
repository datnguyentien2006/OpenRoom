//! Meetings: the scheduling record and its state machine.
//!
//! The APK separates an instant meeting from a scheduled one and holds a set of
//! per-meeting options (waiting room, mute-on-entry, passcode enforcement) that
//! every join checks. That is exactly the split here: [`Meeting`] is the stored
//! record, [`MeetingOptions`] is the policy the server consults on join.

use zoom_json::Json;

use crate::error::CoreError;
use crate::id::{validate_display_name, validate_meeting_passcode, MeetingNumber, UserId};

/// How the meeting came into being.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleKind {
    /// Started on demand, with no prior record.
    Instant,
    /// Created for a future time.
    Scheduled,
    /// A recurring instance of a scheduled meeting.
    Recurring,
    /// The host's personal meeting room.
    Personal,
}

impl ScheduleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ScheduleKind::Instant => "instant",
            ScheduleKind::Scheduled => "scheduled",
            ScheduleKind::Recurring => "recurring",
            ScheduleKind::Personal => "personal",
        }
    }

    pub fn parse(text: &str) -> Result<ScheduleKind, CoreError> {
        match text {
            "instant" => Ok(ScheduleKind::Instant),
            "scheduled" => Ok(ScheduleKind::Scheduled),
            "recurring" => Ok(ScheduleKind::Recurring),
            "personal" => Ok(ScheduleKind::Personal),
            other => Err(CoreError::invalid(format!("unknown schedule kind `{other}`"))),
        }
    }
}

/// The lifecycle position of a meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingState {
    /// Created or scheduled, not yet running.
    Waiting,
    /// In progress.
    Active,
    /// Finished; participants have been released.
    Ended,
}

impl MeetingState {
    pub fn as_str(self) -> &'static str {
        match self {
            MeetingState::Waiting => "waiting",
            MeetingState::Active => "active",
            MeetingState::Ended => "ended",
        }
    }

    pub fn parse(text: &str) -> Result<MeetingState, CoreError> {
        match text {
            "waiting" => Ok(MeetingState::Waiting),
            "active" => Ok(MeetingState::Active),
            "ended" => Ok(MeetingState::Ended),
            other => Err(CoreError::invalid(format!("unknown meeting state `{other}`"))),
        }
    }
}

/// Per-meeting policy, consulted on every join.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeetingOptions {
    /// Participants wait until the host admits them.
    pub waiting_room: bool,
    /// Start every participant muted (mic off) except the host.
    pub mute_on_entry: bool,
    /// A passcode is required to join.
    pub require_passcode: bool,
    /// Participants may join before the host arrives.
    pub join_before_host: bool,
    /// Participants may share their screen.
    pub allow_screen_share: bool,
    /// Participants may post in in-meeting chat.
    pub allow_chat: bool,
    /// The meeting may be recorded.
    pub allow_recording: bool,
    /// Start recording as soon as the meeting goes active.
    pub auto_record: bool,
    /// Host video on when the meeting starts.
    pub host_video: bool,
    /// Participant video on when a participant joins.
    pub participant_video: bool,
}

impl Default for MeetingOptions {
    fn default() -> Self {
        MeetingOptions {
            waiting_room: true,
            mute_on_entry: false,
            require_passcode: true,
            join_before_host: false,
            allow_screen_share: true,
            allow_chat: true,
            allow_recording: false,
            auto_record: false,
            host_video: true,
            participant_video: false,
        }
    }
}

impl MeetingOptions {
    pub fn to_json(&self) -> Json {
        Json::object([
            ("waiting_room", Json::Bool(self.waiting_room)),
            ("mute_on_entry", Json::Bool(self.mute_on_entry)),
            ("require_passcode", Json::Bool(self.require_passcode)),
            ("join_before_host", Json::Bool(self.join_before_host)),
            ("allow_screen_share", Json::Bool(self.allow_screen_share)),
            ("allow_chat", Json::Bool(self.allow_chat)),
            ("allow_recording", Json::Bool(self.allow_recording)),
            ("auto_record", Json::Bool(self.auto_record)),
            ("host_video", Json::Bool(self.host_video)),
            ("participant_video", Json::Bool(self.participant_video)),
        ])
    }

    pub fn from_json(value: &Json) -> Result<MeetingOptions, CoreError> {
        Ok(MeetingOptions {
            waiting_room: value.bool_field("waiting_room")?,
            mute_on_entry: value.bool_field("mute_on_entry")?,
            require_passcode: value.bool_field("require_passcode")?,
            join_before_host: value.bool_field("join_before_host")?,
            allow_screen_share: value.bool_field("allow_screen_share")?,
            allow_chat: value.bool_field("allow_chat")?,
            allow_recording: value.bool_field("allow_recording")?,
            auto_record: value.bool_field("auto_record")?,
            host_video: value.bool_field("host_video")?,
            participant_video: value.bool_field("participant_video")?,
        })
    }
}

/// A meeting record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meeting {
    pub number: MeetingNumber,
    pub host: UserId,
    pub topic: String,
    pub agenda: String,
    /// Present only when a passcode is enforced; hashed at rest by the store.
    pub passcode: Option<String>,
    pub kind: ScheduleKind,
    pub options: MeetingOptions,
    pub state: MeetingState,
    /// Scheduled start (Unix millis); equal to `created_at` for instant meetings.
    pub scheduled_for: i64,
    pub duration_minutes: u32,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

impl Meeting {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        number: MeetingNumber,
        host: UserId,
        topic: &str,
        passcode: Option<&str>,
        kind: ScheduleKind,
        options: MeetingOptions,
        scheduled_for: i64,
        duration_minutes: u32,
        created_at: i64,
    ) -> Result<Meeting, CoreError> {
        let passcode = match passcode {
            Some(p) => Some(validate_meeting_passcode(p)?),
            None => None,
        };
        if options.require_passcode && passcode.is_none() {
            return Err(CoreError::invalid(
                "the meeting requires a passcode but none was given",
            ));
        }
        if !(1..=1440).contains(&duration_minutes) {
            return Err(CoreError::invalid(
                "a meeting duration must be 1 to 1440 minutes",
            ));
        }
        Ok(Meeting {
            number,
            host,
            topic: validate_display_name(topic)?,
            agenda: String::new(),
            passcode,
            kind,
            options,
            state: MeetingState::Waiting,
            scheduled_for,
            duration_minutes,
            created_at,
            started_at: None,
            ended_at: None,
        })
    }

    /// Begin the meeting. Idempotent while already active.
    pub fn start(&mut self, now: i64) -> Result<(), CoreError> {
        match self.state {
            MeetingState::Waiting => {
                self.state = MeetingState::Active;
                self.started_at = Some(now);
                Ok(())
            }
            MeetingState::Active => Ok(()),
            MeetingState::Ended => Err(CoreError::conflict("the meeting has already ended")),
        }
    }

    /// End the meeting. Idempotent once ended.
    pub fn end(&mut self, now: i64) -> Result<(), CoreError> {
        match self.state {
            MeetingState::Waiting => {
                // A scheduled meeting cancelled before it started.
                self.state = MeetingState::Ended;
                self.ended_at = Some(now);
                Ok(())
            }
            MeetingState::Active => {
                self.state = MeetingState::Ended;
                self.ended_at = Some(now);
                Ok(())
            }
            MeetingState::Ended => Ok(()),
        }
    }

    /// Whether a participant carrying `passcode` may join right now.
    pub fn check_join(&self, passcode: Option<&str>) -> Result<(), CoreError> {
        match self.state {
            MeetingState::Ended => {
                return Err(CoreError::conflict("the meeting has ended"));
            }
            MeetingState::Waiting => {
                if !self.options.join_before_host {
                    return Err(CoreError::forbidden(
                        "the host has not started the meeting",
                    ));
                }
            }
            MeetingState::Active => {}
        }
        if self.options.require_passcode {
            let given = passcode.ok_or_else(|| CoreError::forbidden("a passcode is required"))?;
            let expected = self
                .passcode
                .as_deref()
                .ok_or_else(|| CoreError::invalid("the meeting is missing its passcode"))?;
            if given != expected {
                return Err(CoreError::forbidden("the passcode is incorrect"));
            }
        }
        Ok(())
    }

    pub fn is_active(&self) -> bool {
        self.state == MeetingState::Active
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("number", self.number.to_json()),
            ("host", self.host.to_json()),
            ("topic", Json::string(&self.topic)),
            ("agenda", Json::string(&self.agenda)),
            ("passcode", self.passcode.clone().into()),
            ("kind", Json::string(self.kind.as_str())),
            ("options", self.options.to_json()),
            ("state", Json::string(self.state.as_str())),
            ("scheduled_for", Json::Int(self.scheduled_for)),
            ("duration_minutes", Json::Int(self.duration_minutes as i64)),
            ("created_at", Json::Int(self.created_at)),
            ("started_at", self.started_at.into()),
            ("ended_at", self.ended_at.into()),
        ])
    }

    pub fn from_json(value: &Json) -> Result<Meeting, CoreError> {
        let passcode = value.opt_str_field("passcode")?.map(str::to_string);
        let meeting = Meeting {
            number: MeetingNumber::from_json(value.field("number")?)?,
            host: UserId::from_json(value.field("host")?)?,
            topic: validate_display_name(value.str_field("topic")?)?,
            agenda: value.opt_str_field("agenda")?.unwrap_or("").to_string(),
            passcode,
            kind: ScheduleKind::parse(value.str_field("kind")?)?,
            options: MeetingOptions::from_json(value.field("options")?)?,
            state: MeetingState::parse(value.str_field("state")?)?,
            scheduled_for: value.i64_field("scheduled_for")?,
            duration_minutes: value.u64_field("duration_minutes")? as u32,
            created_at: value.i64_field("created_at")?,
            started_at: value.get("started_at").and_then(Json::as_i64),
            ended_at: value.get("ended_at").and_then(Json::as_i64),
        };
        Ok(meeting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meeting(passcode: Option<&str>, waiting: bool) -> Meeting {
        let opts = MeetingOptions {
            waiting_room: waiting,
            ..Default::default()
        };
        Meeting::new(
            MeetingNumber::new(123_456_789).unwrap(),
            UserId::parse("host1").unwrap(),
            "Standup",
            passcode,
            ScheduleKind::Instant,
            opts,
            0,
            30,
            0,
        )
        .unwrap()
    }

    #[test]
    fn a_required_passcode_must_be_present() {
        // Passing None with the default (passcode required) is rejected.
        assert!(Meeting::new(
            MeetingNumber::new(123_456_789).unwrap(),
            UserId::parse("h").unwrap(),
            "T",
            None,
            ScheduleKind::Instant,
            MeetingOptions::default(),
            0,
            30,
            0,
        )
        .is_err());
        // With the requirement turned off, no passcode is fine.
        let relaxed = MeetingOptions {
            require_passcode: false,
            ..Default::default()
        };
        assert!(Meeting::new(
            MeetingNumber::new(123_456_789).unwrap(),
            UserId::parse("h").unwrap(),
            "T",
            None,
            ScheduleKind::Instant,
            relaxed,
            0,
            30,
            0,
        )
        .is_ok());
    }

    #[test]
    fn join_checks_state_and_passcode() {
        let m = meeting(Some("abc123"), true);
        // Not started, no join-before-host.
        assert!(m.check_join(Some("abc123")).is_err());
        let mut started = m.clone();
        started.start(10).unwrap();
        assert!(started.check_join(Some("abc123")).is_ok());
        assert!(started.check_join(Some("wrong")).is_err());
        assert!(started.check_join(None).is_err());
    }

    #[test]
    fn lifecycle_is_idempotent_and_terminal() {
        let mut m = meeting(Some("abc123"), false);
        m.start(1).unwrap();
        m.start(2).unwrap(); // idempotent
        assert_eq!(m.started_at, Some(1));
        m.end(3).unwrap();
        m.end(4).unwrap(); // idempotent, keeps first end
        assert_eq!(m.ended_at, Some(3));
        assert!(m.start(5).is_err());
        assert!(m.check_join(Some("abc123")).is_err());
    }

    #[test]
    fn json_round_trips() {
        let mut m = meeting(Some("abc123"), true);
        m.agenda = "Talk about the thing".into();
        m.start(7).unwrap();
        let back = Meeting::from_json(&m.to_json()).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn duration_is_bounded() {
        let r = Meeting::new(
            MeetingNumber::new(123_456_789).unwrap(),
            UserId::parse("h").unwrap(),
            "T",
            Some("abcd"),
            ScheduleKind::Instant,
            MeetingOptions::default(),
            0,
            0,
            0,
        );
        assert!(r.is_err());
    }
}
