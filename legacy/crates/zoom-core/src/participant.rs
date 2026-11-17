//! A person's presence inside one meeting.
//!
//! The waiting room is a real state: a participant can be in the meeting's
//! roster yet not in the meeting. The client's participant list therefore shows
//! [`ParticipationState::Waiting`] entries greyed out until the host admits them.

use zoom_json::Json;

use crate::error::CoreError;
use crate::id::{validate_display_name, UserId};

/// The authority a participant holds in a meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingRole {
    Host,
    Cohost,
    Participant,
}

impl MeetingRole {
    pub fn as_str(self) -> &'static str {
        match self {
            MeetingRole::Host => "host",
            MeetingRole::Cohost => "cohost",
            MeetingRole::Participant => "participant",
        }
    }

    pub fn parse(text: &str) -> Result<MeetingRole, CoreError> {
        match text {
            "host" => Ok(MeetingRole::Host),
            "cohost" => Ok(MeetingRole::Cohost),
            "participant" => Ok(MeetingRole::Participant),
            other => Err(CoreError::invalid(format!("unknown meeting role `{other}`"))),
        }
    }

    /// Host or cohost: may mute others, admit the waiting room, end the meeting.
    pub fn is_privileged(self) -> bool {
        matches!(self, MeetingRole::Host | MeetingRole::Cohost)
    }
}

/// Where a participant currently is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParticipationState {
    /// In the waiting room.
    Waiting,
    /// Admitted and in the meeting.
    Joined,
    /// Has left (voluntarily or removed).
    Left,
}

impl ParticipationState {
    pub fn as_str(self) -> &'static str {
        match self {
            ParticipationState::Waiting => "waiting",
            ParticipationState::Joined => "joined",
            ParticipationState::Left => "left",
        }
    }

    pub fn parse(text: &str) -> Result<ParticipationState, CoreError> {
        match text {
            "waiting" => Ok(ParticipationState::Waiting),
            "joined" => Ok(ParticipationState::Joined),
            "left" => Ok(ParticipationState::Left),
            other => Err(CoreError::invalid(format!(
                "unknown participation state `{other}`"
            ))),
        }
    }
}

/// One person's membership of one meeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Participant {
    /// The account id, when the participant is a registered user.
    pub user: Option<UserId>,
    pub display_name: String,
    pub role: MeetingRole,
    pub state: ParticipationState,
    /// Microphone muted.
    pub muted: bool,
    /// Camera on.
    pub video_on: bool,
    /// Currently sharing their screen.
    pub screen_sharing: bool,
    /// Hand raised, awaiting the host's attention.
    pub hand_raised: bool,
    /// Sent to the waiting room rather than admitted.
    pub in_waiting_room: bool,
    pub joined_at: Option<i64>,
    pub left_at: Option<i64>,
}

impl Participant {
    pub fn new(
        user: Option<UserId>,
        display_name: &str,
        role: MeetingRole,
    ) -> Result<Participant, CoreError> {
        Ok(Participant {
            user,
            display_name: validate_display_name(display_name)?,
            role,
            state: ParticipationState::Waiting,
            muted: false,
            video_on: false,
            screen_sharing: false,
            hand_raised: false,
            in_waiting_room: false,
            joined_at: None,
            left_at: None,
        })
    }

    /// Admit from the waiting room. Only valid for a waiting participant.
    pub fn admit(&mut self, now: i64) -> Result<(), CoreError> {
        match self.state {
            ParticipationState::Waiting => {
                self.state = ParticipationState::Joined;
                self.in_waiting_room = false;
                self.joined_at = Some(now);
                Ok(())
            }
            ParticipationState::Joined => Ok(()),
            ParticipationState::Left => {
                Err(CoreError::conflict("the participant has already left"))
            }
        }
    }

    /// Put a not-yet-admitted participant in the waiting room.
    pub fn wait(&mut self) {
        if self.state == ParticipationState::Waiting {
            self.in_waiting_room = true;
            self.muted = true;
            self.video_on = false;
        }
    }

    pub fn leave(&mut self, now: i64) -> Result<(), CoreError> {
        if self.state == ParticipationState::Left {
            return Ok(());
        }
        self.state = ParticipationState::Left;
        self.left_at = Some(now);
        self.screen_sharing = false;
        self.hand_raised = false;
        Ok(())
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    pub fn set_video(&mut self, on: bool) {
        self.video_on = on;
    }

    pub fn is_in_meeting(&self) -> bool {
        self.state == ParticipationState::Joined
    }

    /// The mute a participant should start with, given the meeting policy.
    pub fn apply_entry_policy(&mut self, mute_on_entry: bool, video_on_entry: bool) {
        if self.role == MeetingRole::Host {
            self.muted = false;
            self.video_on = video_on_entry;
        } else {
            self.muted = mute_on_entry;
            self.video_on = video_on_entry;
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("user", self.user.as_ref().map(UserId::to_json).unwrap_or(Json::Null)),
            ("display_name", Json::string(&self.display_name)),
            ("role", Json::string(self.role.as_str())),
            ("state", Json::string(self.state.as_str())),
            ("muted", Json::Bool(self.muted)),
            ("video_on", Json::Bool(self.video_on)),
            ("screen_sharing", Json::Bool(self.screen_sharing)),
            ("hand_raised", Json::Bool(self.hand_raised)),
            ("in_waiting_room", Json::Bool(self.in_waiting_room)),
            ("joined_at", self.joined_at.into()),
            ("left_at", self.left_at.into()),
        ])
    }

    pub fn from_json(value: &Json) -> Result<Participant, CoreError> {
        let user = match value.get("user") {
            None | Some(Json::Null) => None,
            Some(v) => Some(UserId::from_json(v)?),
        };
        Ok(Participant {
            user,
            display_name: validate_display_name(value.str_field("display_name")?)?,
            role: MeetingRole::parse(value.str_field("role")?)?,
            state: ParticipationState::parse(value.str_field("state")?)?,
            muted: value.bool_field("muted")?,
            video_on: value.bool_field("video_on")?,
            screen_sharing: value.bool_field("screen_sharing")?,
            hand_raised: value.bool_field("hand_raised")?,
            in_waiting_room: value.bool_field("in_waiting_room")?,
            joined_at: value.get("joined_at").and_then(Json::as_i64),
            left_at: value.get("left_at").and_then(Json::as_i64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admit_then_leave_is_ordered() {
        let mut p = Participant::new(None, "Guest", MeetingRole::Participant).unwrap();
        p.wait();
        assert!(p.in_waiting_room);
        assert!(!p.is_in_meeting());
        p.admit(5).unwrap();
        assert!(p.is_in_meeting());
        assert_eq!(p.joined_at, Some(5));
        p.admit(6).unwrap(); // idempotent, keeps first admit time
        assert_eq!(p.joined_at, Some(5));
        p.leave(7).unwrap();
        assert_eq!(p.left_at, Some(7));
        assert!(p.admit(8).is_err());
    }

    #[test]
    fn entry_policy_mutes_participants_but_not_the_host() {
        let mut guest = Participant::new(None, "G", MeetingRole::Participant).unwrap();
        guest.apply_entry_policy(true, false);
        assert!(guest.muted);
        let mut host = Participant::new(None, "H", MeetingRole::Host).unwrap();
        host.apply_entry_policy(true, true);
        assert!(!host.muted);
        assert!(host.video_on);
    }

    #[test]
    fn json_round_trips_with_and_without_a_user() {
        let mut p = Participant::new(
            Some(UserId::parse("u1").unwrap()),
            "Ann",
            MeetingRole::Cohost,
        )
        .unwrap();
        p.admit(3).unwrap();
        p.set_muted(true);
        let back = Participant::from_json(&p.to_json()).unwrap();
        assert_eq!(back, p);

        let guest = Participant::new(None, "G", MeetingRole::Participant).unwrap();
        assert_eq!(
            Participant::from_json(&guest.to_json()).unwrap(),
            guest
        );
    }

    #[test]
    fn privileged_roles() {
        assert!(MeetingRole::Host.is_privileged());
        assert!(MeetingRole::Cohost.is_privileged());
        assert!(!MeetingRole::Participant.is_privileged());
        assert!(MeetingRole::parse("nobody").is_err());
    }
}
