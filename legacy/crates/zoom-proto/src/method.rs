//! The method table.
//!
//! Every client-to-server call is one variant. The variant carries typed
//! arguments, and the codec maps it to and from the JSON `params` object. Adding
//! a method means adding a variant and its two arms here; nothing else in the
//! workspace needs to change to route it.

use zoom_core::chat::ChatTarget;
use zoom_core::id::{CallId, ClipId, MeetingNumber, NoteId, UserId};
use zoom_core::meeting::MeetingOptions;
use zoom_json::Json;

use crate::error::ProtoError;

/// How a privileged participant names another participant, since a waiting-room
/// guest may have no account id yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParticipantRef {
    User(UserId),
    Name(String),
}

impl ParticipantRef {
    pub fn to_json(&self) -> Json {
        match self {
            ParticipantRef::User(id) => Json::object([
                ("kind", Json::string("user")),
                ("user", id.to_json()),
            ]),
            ParticipantRef::Name(name) => Json::object([
                ("kind", Json::string("name")),
                ("name", Json::string(name)),
            ]),
        }
    }

    pub fn from_json(value: &Json) -> Result<ParticipantRef, ProtoError> {
        match value.str_field("kind")? {
            "user" => Ok(ParticipantRef::User(UserId::from_json(
                value.field("user")?,
            )?)),
            "name" => Ok(ParticipantRef::Name(
                value.str_field("name")?.to_string(),
            )),
            other => Err(ProtoError::decode(format!(
                "unknown participant reference `{other}`"
            ))),
        }
    }
}

/// One client-to-server call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    // -- accounts -------------------------------------------------------
    Register {
        email: String,
        display_name: String,
        password: String,
    },
    Login {
        email: String,
        password: String,
    },
    Logout,
    WhoAmI,
    UpdateProfile {
        display_name: Option<String>,
        email: Option<String>,
    },

    // -- meetings -------------------------------------------------------
    ScheduleMeeting {
        topic: String,
        passcode: Option<String>,
        scheduled_for: i64,
        duration_minutes: u32,
        options: MeetingOptions,
    },
    StartInstantMeeting {
        topic: String,
        passcode: Option<String>,
        options: MeetingOptions,
    },
    StartMeeting {
        number: MeetingNumber,
    },
    EndMeeting {
        number: MeetingNumber,
    },
    GetMeeting {
        number: MeetingNumber,
    },
    ListMeetings,
    JoinMeeting {
        number: MeetingNumber,
        passcode: Option<String>,
        display_name: Option<String>,
    },
    LeaveMeeting {
        number: MeetingNumber,
    },
    ListParticipants {
        number: MeetingNumber,
    },
    AdmitParticipant {
        number: MeetingNumber,
        peer: ParticipantRef,
    },
    RemoveParticipant {
        number: MeetingNumber,
        peer: ParticipantRef,
    },
    MuteParticipant {
        number: MeetingNumber,
        peer: ParticipantRef,
        muted: bool,
    },
    SetOwnMedia {
        number: MeetingNumber,
        muted: bool,
        video: bool,
    },
    RaiseHand {
        number: MeetingNumber,
        raised: bool,
    },
    SetScreenShare {
        number: MeetingNumber,
        sharing: bool,
    },

    // -- in-meeting chat ------------------------------------------------
    SendChat {
        number: MeetingNumber,
        to: ChatTarget,
        body: String,
    },
    ListChat {
        number: MeetingNumber,
    },

    // -- phone ----------------------------------------------------------
    PlaceCall {
        peer_number: String,
    },
    AnswerCall {
        call: CallId,
    },
    DeclineCall {
        call: CallId,
    },
    HangUpCall {
        call: CallId,
    },
    TransferCall {
        call: CallId,
        to: String,
    },
    ListCalls,

    // -- notes ----------------------------------------------------------
    CreateNote {
        meeting: Option<MeetingNumber>,
        body: String,
    },
    ListNotes,
    EditNote {
        note: NoteId,
        body: String,
    },
    DeleteNote {
        note: NoteId,
    },

    // -- clips ----------------------------------------------------------
    StartClip {
        meeting: Option<MeetingNumber>,
        title: String,
    },
    StopClip {
        clip: ClipId,
        duration_seconds: u32,
        size_bytes: u64,
    },
    ListClips,
    GetClip {
        clip: ClipId,
    },

    /// Close the session cleanly.
    Goodbye,
}

impl Method {
    pub fn name(&self) -> &'static str {
        match self {
            Method::Register { .. } => "register",
            Method::Login { .. } => "login",
            Method::Logout => "logout",
            Method::WhoAmI => "whoami",
            Method::UpdateProfile { .. } => "update_profile",
            Method::ScheduleMeeting { .. } => "schedule_meeting",
            Method::StartInstantMeeting { .. } => "start_instant_meeting",
            Method::StartMeeting { .. } => "start_meeting",
            Method::EndMeeting { .. } => "end_meeting",
            Method::GetMeeting { .. } => "get_meeting",
            Method::ListMeetings => "list_meetings",
            Method::JoinMeeting { .. } => "join_meeting",
            Method::LeaveMeeting { .. } => "leave_meeting",
            Method::ListParticipants { .. } => "list_participants",
            Method::AdmitParticipant { .. } => "admit_participant",
            Method::RemoveParticipant { .. } => "remove_participant",
            Method::MuteParticipant { .. } => "mute_participant",
            Method::SetOwnMedia { .. } => "set_own_media",
            Method::RaiseHand { .. } => "raise_hand",
            Method::SetScreenShare { .. } => "set_screen_share",
            Method::SendChat { .. } => "send_chat",
            Method::ListChat { .. } => "list_chat",
            Method::PlaceCall { .. } => "place_call",
            Method::AnswerCall { .. } => "answer_call",
            Method::DeclineCall { .. } => "decline_call",
            Method::HangUpCall { .. } => "hang_up_call",
            Method::TransferCall { .. } => "transfer_call",
            Method::ListCalls => "list_calls",
            Method::CreateNote { .. } => "create_note",
            Method::ListNotes => "list_notes",
            Method::EditNote { .. } => "edit_note",
            Method::DeleteNote { .. } => "delete_note",
            Method::StartClip { .. } => "start_clip",
            Method::StopClip { .. } => "stop_clip",
            Method::ListClips => "list_clips",
            Method::GetClip { .. } => "get_clip",
            Method::Goodbye => "goodbye",
        }
    }

    pub fn to_params(&self) -> Json {
        match self {
            Method::Register {
                email,
                display_name,
                password,
            } => Json::object([
                ("email", Json::string(email)),
                ("display_name", Json::string(display_name)),
                ("password", Json::string(password)),
            ]),
            Method::Login { email, password } => Json::object([
                ("email", Json::string(email)),
                ("password", Json::string(password)),
            ]),
            Method::Logout | Method::WhoAmI | Method::ListMeetings | Method::ListCalls
            | Method::ListNotes | Method::ListClips | Method::Goodbye => Json::empty_object(),
            Method::UpdateProfile {
                display_name,
                email,
            } => Json::object([
                ("display_name", display_name.clone().into()),
                ("email", email.clone().into()),
            ]),
            Method::ScheduleMeeting {
                topic,
                passcode,
                scheduled_for,
                duration_minutes,
                options,
            } => Json::object([
                ("topic", Json::string(topic)),
                ("passcode", passcode.clone().into()),
                ("scheduled_for", Json::Int(*scheduled_for)),
                ("duration_minutes", Json::Int(*duration_minutes as i64)),
                ("options", options.to_json()),
            ]),
            Method::StartInstantMeeting {
                topic,
                passcode,
                options,
            } => Json::object([
                ("topic", Json::string(topic)),
                ("passcode", passcode.clone().into()),
                ("options", options.to_json()),
            ]),
            Method::StartMeeting { number }
            | Method::EndMeeting { number }
            | Method::GetMeeting { number }
            | Method::LeaveMeeting { number }
            | Method::ListParticipants { number }
            | Method::ListChat { number } => Json::object([("number", number.to_json())]),
            Method::JoinMeeting {
                number,
                passcode,
                display_name,
            } => Json::object([
                ("number", number.to_json()),
                ("passcode", passcode.clone().into()),
                ("display_name", display_name.clone().into()),
            ]),
            Method::AdmitParticipant { number, peer }
            | Method::RemoveParticipant { number, peer } => Json::object([
                ("number", number.to_json()),
                ("peer", peer.to_json()),
            ]),
            Method::MuteParticipant {
                number,
                peer,
                muted,
            } => Json::object([
                ("number", number.to_json()),
                ("peer", peer.to_json()),
                ("muted", Json::Bool(*muted)),
            ]),
            Method::SetOwnMedia {
                number,
                muted,
                video,
            } => Json::object([
                ("number", number.to_json()),
                ("muted", Json::Bool(*muted)),
                ("video", Json::Bool(*video)),
            ]),
            Method::RaiseHand { number, raised } => Json::object([
                ("number", number.to_json()),
                ("raised", Json::Bool(*raised)),
            ]),
            Method::SetScreenShare { number, sharing } => Json::object([
                ("number", number.to_json()),
                ("sharing", Json::Bool(*sharing)),
            ]),
            Method::SendChat { number, to, body } => Json::object([
                ("number", number.to_json()),
                ("to", to.to_json()),
                ("body", Json::string(body)),
            ]),
            Method::PlaceCall { peer_number } => {
                Json::object([("peer_number", Json::string(peer_number))])
            }
            Method::AnswerCall { call }
            | Method::DeclineCall { call }
            | Method::HangUpCall { call } => Json::object([("call", call.to_json())]),
            Method::TransferCall { call, to } => Json::object([
                ("call", call.to_json()),
                ("to", Json::string(to)),
            ]),
            Method::CreateNote { meeting, body } => Json::object([
                ("meeting", meeting.map(|m| m.to_json()).unwrap_or(Json::Null)),
                ("body", Json::string(body)),
            ]),
            Method::EditNote { note, body } => Json::object([
                ("note", note.to_json()),
                ("body", Json::string(body)),
            ]),
            Method::DeleteNote { note } => Json::object([("note", note.to_json())]),
            Method::StartClip { meeting, title } => Json::object([
                ("meeting", meeting.map(|m| m.to_json()).unwrap_or(Json::Null)),
                ("title", Json::string(title)),
            ]),
            Method::StopClip {
                clip,
                duration_seconds,
                size_bytes,
            } => Json::object([
                ("clip", clip.to_json()),
                ("duration_seconds", Json::Int(*duration_seconds as i64)),
                ("size_bytes", Json::Int(*size_bytes as i64)),
            ]),
            Method::GetClip { clip } => Json::object([("clip", clip.to_json())]),
        }
    }

    pub fn from_params(name: &str, params: &Json) -> Result<Method, ProtoError> {
        fn number(params: &Json) -> Result<MeetingNumber, ProtoError> {
            Ok(MeetingNumber::from_json(params.field("number")?)?)
        }
        fn opt_meeting(params: &Json) -> Result<Option<MeetingNumber>, ProtoError> {
            match params.get("meeting") {
                None | Some(Json::Null) => Ok(None),
                Some(v) => Ok(Some(MeetingNumber::from_json(v)?)),
            }
        }
        fn opt_string(params: &Json, key: &str) -> Result<Option<String>, ProtoError> {
            Ok(params.opt_str_field(key)?.map(str::to_string))
        }
        fn req_string(params: &Json, key: &str) -> Result<String, ProtoError> {
            Ok(params.str_field(key)?.to_string())
        }

        Ok(match name {
            "register" => Method::Register {
                email: req_string(params, "email")?,
                display_name: req_string(params, "display_name")?,
                password: req_string(params, "password")?,
            },
            "login" => Method::Login {
                email: req_string(params, "email")?,
                password: req_string(params, "password")?,
            },
            "logout" => Method::Logout,
            "whoami" => Method::WhoAmI,
            "update_profile" => Method::UpdateProfile {
                display_name: opt_string(params, "display_name")?,
                email: opt_string(params, "email")?,
            },
            "schedule_meeting" => Method::ScheduleMeeting {
                topic: req_string(params, "topic")?,
                passcode: opt_string(params, "passcode")?,
                scheduled_for: params.i64_field("scheduled_for")?,
                duration_minutes: params.u64_field("duration_minutes")? as u32,
                options: MeetingOptions::from_json(params.field("options")?)
                    .map_err(|e| ProtoError::decode(e.to_string()))?,
            },
            "start_instant_meeting" => Method::StartInstantMeeting {
                topic: req_string(params, "topic")?,
                passcode: opt_string(params, "passcode")?,
                options: MeetingOptions::from_json(params.field("options")?)
                    .map_err(|e| ProtoError::decode(e.to_string()))?,
            },
            "start_meeting" => Method::StartMeeting {
                number: number(params)?,
            },
            "end_meeting" => Method::EndMeeting {
                number: number(params)?,
            },
            "get_meeting" => Method::GetMeeting {
                number: number(params)?,
            },
            "list_meetings" => Method::ListMeetings,
            "join_meeting" => Method::JoinMeeting {
                number: number(params)?,
                passcode: opt_string(params, "passcode")?,
                display_name: opt_string(params, "display_name")?,
            },
            "leave_meeting" => Method::LeaveMeeting {
                number: number(params)?,
            },
            "list_participants" => Method::ListParticipants {
                number: number(params)?,
            },
            "admit_participant" => Method::AdmitParticipant {
                number: number(params)?,
                peer: ParticipantRef::from_json(params.field("peer")?)?,
            },
            "remove_participant" => Method::RemoveParticipant {
                number: number(params)?,
                peer: ParticipantRef::from_json(params.field("peer")?)?,
            },
            "mute_participant" => Method::MuteParticipant {
                number: number(params)?,
                peer: ParticipantRef::from_json(params.field("peer")?)?,
                muted: params.bool_field("muted")?,
            },
            "set_own_media" => Method::SetOwnMedia {
                number: number(params)?,
                muted: params.bool_field("muted")?,
                video: params.bool_field("video")?,
            },
            "raise_hand" => Method::RaiseHand {
                number: number(params)?,
                raised: params.bool_field("raised")?,
            },
            "set_screen_share" => Method::SetScreenShare {
                number: number(params)?,
                sharing: params.bool_field("sharing")?,
            },
            "send_chat" => Method::SendChat {
                number: number(params)?,
                to: ChatTarget::from_json(params.field("to")?)
                    .map_err(|e| ProtoError::decode(e.to_string()))?,
                body: req_string(params, "body")?,
            },
            "list_chat" => Method::ListChat {
                number: number(params)?,
            },
            "place_call" => Method::PlaceCall {
                peer_number: req_string(params, "peer_number")?,
            },
            "answer_call" => Method::AnswerCall {
                call: CallId::from_json(params.field("call")?)?,
            },
            "decline_call" => Method::DeclineCall {
                call: CallId::from_json(params.field("call")?)?,
            },
            "hang_up_call" => Method::HangUpCall {
                call: CallId::from_json(params.field("call")?)?,
            },
            "transfer_call" => Method::TransferCall {
                call: CallId::from_json(params.field("call")?)?,
                to: req_string(params, "to")?,
            },
            "list_calls" => Method::ListCalls,
            "create_note" => Method::CreateNote {
                meeting: opt_meeting(params)?,
                body: req_string(params, "body")?,
            },
            "list_notes" => Method::ListNotes,
            "edit_note" => Method::EditNote {
                note: NoteId::from_json(params.field("note")?)?,
                body: req_string(params, "body")?,
            },
            "delete_note" => Method::DeleteNote {
                note: NoteId::from_json(params.field("note")?)?,
            },
            "start_clip" => Method::StartClip {
                meeting: opt_meeting(params)?,
                title: req_string(params, "title")?,
            },
            "stop_clip" => Method::StopClip {
                clip: ClipId::from_json(params.field("clip")?)?,
                duration_seconds: params.u64_field("duration_seconds")? as u32,
                size_bytes: params.u64_field("size_bytes")?,
            },
            "list_clips" => Method::ListClips,
            "get_clip" => Method::GetClip {
                clip: ClipId::from_json(params.field("clip")?)?,
            },
            "goodbye" => Method::Goodbye,
            other => return Err(ProtoError::UnknownMethod(other.to_string())),
        })
    }
}

#[allow(clippy::unwrap_used)]
#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(method: Method) {
        let params = method.to_params();
        let back = Method::from_params(method.name(), &params).expect("decodes");
        assert_eq!(back, method, "round trip for {}", method.name());
    }

    #[test]
    fn every_method_round_trips() {
        let num = MeetingNumber::new(123_456_789).unwrap();
        let uid = UserId::parse("u1").unwrap();
        let opts = MeetingOptions::default();
        round_trip(Method::Register {
            email: "a@b.com".into(),
            display_name: "Ann".into(),
            password: "pw".into(),
        });
        round_trip(Method::Login {
            email: "a@b.com".into(),
            password: "pw".into(),
        });
        round_trip(Method::Logout);
        round_trip(Method::WhoAmI);
        round_trip(Method::UpdateProfile {
            display_name: Some("Ann".into()),
            email: None,
        });
        round_trip(Method::ScheduleMeeting {
            topic: "Standup".into(),
            passcode: Some("abcd".into()),
            scheduled_for: 1_700_000_000_000,
            duration_minutes: 30,
            options: opts,
        });
        round_trip(Method::StartInstantMeeting {
            topic: "Now".into(),
            passcode: None,
            options: opts,
        });
        round_trip(Method::StartMeeting { number: num });
        round_trip(Method::EndMeeting { number: num });
        round_trip(Method::GetMeeting { number: num });
        round_trip(Method::ListMeetings);
        round_trip(Method::JoinMeeting {
            number: num,
            passcode: Some("abcd".into()),
            display_name: Some("Ann".into()),
        });
        round_trip(Method::LeaveMeeting { number: num });
        round_trip(Method::ListParticipants { number: num });
        round_trip(Method::AdmitParticipant {
            number: num,
            peer: ParticipantRef::User(uid.clone()),
        });
        round_trip(Method::RemoveParticipant {
            number: num,
            peer: ParticipantRef::Name("Guest".into()),
        });
        round_trip(Method::MuteParticipant {
            number: num,
            peer: ParticipantRef::User(uid.clone()),
            muted: true,
        });
        round_trip(Method::SetOwnMedia {
            number: num,
            muted: false,
            video: true,
        });
        round_trip(Method::RaiseHand {
            number: num,
            raised: true,
        });
        round_trip(Method::SetScreenShare {
            number: num,
            sharing: true,
        });
        round_trip(Method::SendChat {
            number: num,
            to: ChatTarget::Everyone,
            body: "hi".into(),
        });
        round_trip(Method::ListChat { number: num });
        round_trip(Method::PlaceCall {
            peer_number: "+15551234".into(),
        });
        round_trip(Method::AnswerCall {
            call: CallId::parse("c1").unwrap(),
        });
        round_trip(Method::DeclineCall {
            call: CallId::parse("c1").unwrap(),
        });
        round_trip(Method::HangUpCall {
            call: CallId::parse("c1").unwrap(),
        });
        round_trip(Method::TransferCall {
            call: CallId::parse("c1").unwrap(),
            to: "2001".into(),
        });
        round_trip(Method::ListCalls);
        round_trip(Method::CreateNote {
            meeting: Some(num),
            body: "note".into(),
        });
        round_trip(Method::ListNotes);
        round_trip(Method::EditNote {
            note: NoteId::parse("n1").unwrap(),
            body: "edited".into(),
        });
        round_trip(Method::DeleteNote {
            note: NoteId::parse("n1").unwrap(),
        });
        round_trip(Method::StartClip {
            meeting: Some(num),
            title: "Weekly".into(),
        });
        round_trip(Method::StopClip {
            clip: ClipId::parse("cl1").unwrap(),
            duration_seconds: 60,
            size_bytes: 4096,
        });
        round_trip(Method::ListClips);
        round_trip(Method::GetClip {
            clip: ClipId::parse("cl1").unwrap(),
        });
        round_trip(Method::Goodbye);
    }

    #[test]
    fn an_unknown_method_is_rejected() {
        let err = Method::from_params("explode", &Json::empty_object()).unwrap_err();
        assert_eq!(err.code(), "unknown_method");
    }

    #[test]
    fn a_missing_required_param_is_a_decode_error() {
        let params = Json::object([("email", Json::string("a@b.com"))]);
        let err = Method::from_params("login", &params).unwrap_err();
        assert_eq!(err.code(), "decode");
    }
}
