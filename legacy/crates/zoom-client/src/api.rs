//! Typed convenience methods over [`Client::call`].
//!
//! Each returns a domain value parsed from the reply, so callers never handle
//! raw JSON. A reply that does not carry what the method promised is a
//! `ProtoError::Decode`, which keeps a protocol drift loud rather than silent.

use zoom_core::call::Call;
use zoom_core::chat::{ChatMessage, ChatTarget};
use zoom_core::clip::Clip;
use zoom_core::error::CoreError;
use zoom_core::id::{CallId, ClipId, MeetingNumber, NoteId, UserId};
use zoom_core::meeting::{Meeting, MeetingOptions};
use zoom_core::note::Note;
use zoom_core::participant::Participant;
use zoom_core::user::PublicUser;
use zoom_json::Json;
use zoom_proto::{Method, ParticipantRef, ProtoError};

use crate::Client;

/// Map a domain parse failure onto a protocol decode failure.
fn core<T>(result: Result<T, CoreError>) -> Result<T, ProtoError> {
    result.map_err(|e| ProtoError::decode(e.to_string()))
}

fn obj<'a>(value: &'a Json, key: &str) -> Result<&'a Json, ProtoError> {
    Ok(value.field(key)?)
}

fn list<'a>(value: &'a Json, key: &str) -> Result<&'a [Json], ProtoError> {
    Ok(value.array_field(key)?)
}

impl Client {
    // -- accounts -------------------------------------------------------

    pub fn register(
        &mut self,
        email: &str,
        display_name: &str,
        password: &str,
    ) -> Result<PublicUser, ProtoError> {
        let reply = self.call(Method::Register {
            email: email.into(),
            display_name: display_name.into(),
            password: password.into(),
        })?;
        core(PublicUser::from_json(obj(&reply, "user")?))
    }

    pub fn login(&mut self, email: &str, password: &str) -> Result<PublicUser, ProtoError> {
        let reply = self.call(Method::Login {
            email: email.into(),
            password: password.into(),
        })?;
        core(PublicUser::from_json(obj(&reply, "user")?))
    }

    pub fn logout(&mut self) -> Result<(), ProtoError> {
        self.call(Method::Logout).map(|_| ())
    }

    pub fn whoami(&mut self) -> Result<PublicUser, ProtoError> {
        let reply = self.call(Method::WhoAmI)?;
        core(PublicUser::from_json(obj(&reply, "user")?))
    }

    pub fn update_profile(
        &mut self,
        display_name: Option<&str>,
        email: Option<&str>,
    ) -> Result<PublicUser, ProtoError> {
        let reply = self.call(Method::UpdateProfile {
            display_name: display_name.map(str::to_string),
            email: email.map(str::to_string),
        })?;
        core(PublicUser::from_json(obj(&reply, "user")?))
    }

    // -- meetings -------------------------------------------------------

    pub fn schedule_meeting(
        &mut self,
        topic: &str,
        passcode: Option<&str>,
        scheduled_for: i64,
        duration_minutes: u32,
        options: MeetingOptions,
    ) -> Result<Meeting, ProtoError> {
        let reply = self.call(Method::ScheduleMeeting {
            topic: topic.into(),
            passcode: passcode.map(str::to_string),
            scheduled_for,
            duration_minutes,
            options,
        })?;
        core(Meeting::from_json(obj(&reply, "meeting")?))
    }

    pub fn start_instant_meeting(
        &mut self,
        topic: &str,
        passcode: Option<&str>,
        options: MeetingOptions,
    ) -> Result<(Meeting, Participant), ProtoError> {
        let reply = self.call(Method::StartInstantMeeting {
            topic: topic.into(),
            passcode: passcode.map(str::to_string),
            options,
        })?;
        Ok((
            core(Meeting::from_json(obj(&reply, "meeting")?))?,
            core(Participant::from_json(obj(&reply, "participant")?))?,
        ))
    }

    pub fn start_meeting(
        &mut self,
        number: MeetingNumber,
    ) -> Result<(Meeting, Participant), ProtoError> {
        let reply = self.call(Method::StartMeeting { number })?;
        Ok((
            core(Meeting::from_json(obj(&reply, "meeting")?))?,
            core(Participant::from_json(obj(&reply, "participant")?))?,
        ))
    }

    pub fn get_meeting(
        &mut self,
        number: MeetingNumber,
    ) -> Result<(Meeting, Vec<Participant>), ProtoError> {
        let reply = self.call(Method::GetMeeting { number })?;
        let meeting = core(Meeting::from_json(obj(&reply, "meeting")?))?;
        let participants = list(&reply, "participants")?
            .iter()
            .map(|p| core(Participant::from_json(p)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((meeting, participants))
    }

    pub fn list_meetings(&mut self) -> Result<Vec<Meeting>, ProtoError> {
        let reply = self.call(Method::ListMeetings)?;
        list(&reply, "meetings")?
            .iter()
            .map(|m| core(Meeting::from_json(m)))
            .collect()
    }

    pub fn end_meeting(&mut self, number: MeetingNumber) -> Result<Meeting, ProtoError> {
        let reply = self.call(Method::EndMeeting { number })?;
        core(Meeting::from_json(obj(&reply, "meeting")?))
    }

    /// Join a meeting. The bool is true when the caller landed in the waiting
    /// room rather than in the meeting.
    pub fn join_meeting(
        &mut self,
        number: MeetingNumber,
        passcode: Option<&str>,
        display_name: Option<&str>,
    ) -> Result<(Participant, bool), ProtoError> {
        let reply = self.call(Method::JoinMeeting {
            number,
            passcode: passcode.map(str::to_string),
            display_name: display_name.map(str::to_string),
        })?;
        let participant = core(Participant::from_json(obj(&reply, "participant")?))?;
        let waiting = obj(&reply, "waiting")?
            .as_bool()
            .ok_or_else(|| ProtoError::decode("`waiting` is not a bool"))?;
        Ok((participant, waiting))
    }

    pub fn leave_meeting(&mut self, number: MeetingNumber) -> Result<(), ProtoError> {
        self.call(Method::LeaveMeeting { number }).map(|_| ())
    }

    pub fn list_participants(
        &mut self,
        number: MeetingNumber,
    ) -> Result<Vec<Participant>, ProtoError> {
        let reply = self.call(Method::ListParticipants { number })?;
        list(&reply, "participants")?
            .iter()
            .map(|p| core(Participant::from_json(p)))
            .collect()
    }

    pub fn admit(
        &mut self,
        number: MeetingNumber,
        peer: ParticipantRef,
    ) -> Result<Participant, ProtoError> {
        let reply = self.call(Method::AdmitParticipant { number, peer })?;
        core(Participant::from_json(obj(&reply, "participant")?))
    }

    pub fn remove_participant(
        &mut self,
        number: MeetingNumber,
        peer: ParticipantRef,
    ) -> Result<(), ProtoError> {
        self.call(Method::RemoveParticipant { number, peer })
            .map(|_| ())
    }

    pub fn mute_participant(
        &mut self,
        number: MeetingNumber,
        peer: ParticipantRef,
        muted: bool,
    ) -> Result<Participant, ProtoError> {
        let reply = self.call(Method::MuteParticipant {
            number,
            peer,
            muted,
        })?;
        core(Participant::from_json(obj(&reply, "participant")?))
    }

    pub fn set_own_media(
        &mut self,
        number: MeetingNumber,
        muted: bool,
        video: bool,
    ) -> Result<Participant, ProtoError> {
        let reply = self.call(Method::SetOwnMedia {
            number,
            muted,
            video,
        })?;
        core(Participant::from_json(obj(&reply, "participant")?))
    }

    pub fn raise_hand(
        &mut self,
        number: MeetingNumber,
        raised: bool,
    ) -> Result<Participant, ProtoError> {
        let reply = self.call(Method::RaiseHand { number, raised })?;
        core(Participant::from_json(obj(&reply, "participant")?))
    }

    pub fn set_screen_share(
        &mut self,
        number: MeetingNumber,
        sharing: bool,
    ) -> Result<Participant, ProtoError> {
        let reply = self.call(Method::SetScreenShare { number, sharing })?;
        core(Participant::from_json(obj(&reply, "participant")?))
    }

    // -- chat -----------------------------------------------------------

    pub fn send_chat(
        &mut self,
        number: MeetingNumber,
        to: ChatTarget,
        body: &str,
    ) -> Result<ChatMessage, ProtoError> {
        let reply = self.call(Method::SendChat {
            number,
            to,
            body: body.into(),
        })?;
        core(ChatMessage::from_json(obj(&reply, "message")?))
    }

    pub fn list_chat(&mut self, number: MeetingNumber) -> Result<Vec<ChatMessage>, ProtoError> {
        let reply = self.call(Method::ListChat { number })?;
        list(&reply, "messages")?
            .iter()
            .map(|m| core(ChatMessage::from_json(m)))
            .collect()
    }

    // -- phone ----------------------------------------------------------

    pub fn place_call(&mut self, peer_number: &str) -> Result<Call, ProtoError> {
        let reply = self.call(Method::PlaceCall {
            peer_number: peer_number.into(),
        })?;
        core(Call::from_json(obj(&reply, "call")?))
    }

    pub fn answer_call(&mut self, call: CallId) -> Result<Call, ProtoError> {
        let reply = self.call(Method::AnswerCall { call })?;
        core(Call::from_json(obj(&reply, "call")?))
    }

    pub fn decline_call(&mut self, call: CallId) -> Result<Call, ProtoError> {
        let reply = self.call(Method::DeclineCall { call })?;
        core(Call::from_json(obj(&reply, "call")?))
    }

    pub fn hang_up_call(&mut self, call: CallId) -> Result<Call, ProtoError> {
        let reply = self.call(Method::HangUpCall { call })?;
        core(Call::from_json(obj(&reply, "call")?))
    }

    pub fn transfer_call(&mut self, call: CallId, to: &str) -> Result<Call, ProtoError> {
        let reply = self.call(Method::TransferCall {
            call,
            to: to.into(),
        })?;
        core(Call::from_json(obj(&reply, "call")?))
    }

    pub fn list_calls(&mut self) -> Result<Vec<Call>, ProtoError> {
        let reply = self.call(Method::ListCalls)?;
        list(&reply, "calls")?
            .iter()
            .map(|c| core(Call::from_json(c)))
            .collect()
    }

    // -- notes ----------------------------------------------------------

    pub fn create_note(
        &mut self,
        meeting: Option<MeetingNumber>,
        body: &str,
    ) -> Result<Note, ProtoError> {
        let reply = self.call(Method::CreateNote {
            meeting,
            body: body.into(),
        })?;
        core(Note::from_json(obj(&reply, "note")?))
    }

    pub fn list_notes(&mut self) -> Result<Vec<Note>, ProtoError> {
        let reply = self.call(Method::ListNotes)?;
        list(&reply, "notes")?
            .iter()
            .map(|n| core(Note::from_json(n)))
            .collect()
    }

    pub fn edit_note(&mut self, note: NoteId, body: &str) -> Result<Note, ProtoError> {
        let reply = self.call(Method::EditNote {
            note,
            body: body.into(),
        })?;
        core(Note::from_json(obj(&reply, "note")?))
    }

    pub fn delete_note(&mut self, note: NoteId) -> Result<(), ProtoError> {
        self.call(Method::DeleteNote { note }).map(|_| ())
    }

    // -- clips ----------------------------------------------------------

    pub fn start_clip(
        &mut self,
        meeting: Option<MeetingNumber>,
        title: &str,
    ) -> Result<Clip, ProtoError> {
        let reply = self.call(Method::StartClip {
            meeting,
            title: title.into(),
        })?;
        core(Clip::from_json(obj(&reply, "clip")?))
    }

    pub fn stop_clip(
        &mut self,
        clip: ClipId,
        duration_seconds: u32,
        size_bytes: u64,
    ) -> Result<Clip, ProtoError> {
        let reply = self.call(Method::StopClip {
            clip,
            duration_seconds,
            size_bytes,
        })?;
        core(Clip::from_json(obj(&reply, "clip")?))
    }

    pub fn list_clips(&mut self) -> Result<Vec<Clip>, ProtoError> {
        let reply = self.call(Method::ListClips)?;
        list(&reply, "clips")?
            .iter()
            .map(|c| core(Clip::from_json(c)))
            .collect()
    }

    pub fn get_clip(&mut self, clip: ClipId) -> Result<Clip, ProtoError> {
        let reply = self.call(Method::GetClip { clip })?;
        core(Clip::from_json(obj(&reply, "clip")?))
    }
}

/// Re-exported for callers that build a [`ParticipantRef`] by user id.
pub fn by_user(id: UserId) -> ParticipantRef {
    ParticipantRef::User(id)
}

/// Re-exported for callers that build a [`ParticipantRef`] by display name.
pub fn by_name(name: &str) -> ParticipantRef {
    ParticipantRef::Name(name.to_string())
}
