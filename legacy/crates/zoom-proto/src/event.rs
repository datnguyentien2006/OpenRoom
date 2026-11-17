//! Server-pushed events.
//!
//! A client that has joined a meeting keeps its connection open and receives
//! these without asking. They are the push half of the protocol: the roster
//! changing, chat arriving, a call ringing, a clip finishing.

use zoom_core::chat::ChatMessage;
use zoom_core::call::Call;
use zoom_core::clip::Clip;
use zoom_core::id::MeetingNumber;
use zoom_core::participant::Participant;
use zoom_json::Json;

use crate::error::ProtoError;
use crate::method::ParticipantRef;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    MeetingStarted {
        number: MeetingNumber,
    },
    MeetingEnded {
        number: MeetingNumber,
    },
    /// Someone is in the waiting room and needs admitting.
    ParticipantWaiting {
        number: MeetingNumber,
        peer: ParticipantRef,
    },
    ParticipantJoined {
        number: MeetingNumber,
        participant: Participant,
    },
    ParticipantLeft {
        number: MeetingNumber,
        peer: ParticipantRef,
    },
    ChatReceived {
        message: ChatMessage,
    },
    IncomingCall {
        call: Call,
    },
    CallUpdated {
        call: Call,
    },
    ClipReady {
        clip: Clip,
    },
    /// A human-readable message not tied to any entity.
    Notice {
        message: String,
    },
}

impl Event {
    pub fn name(&self) -> &'static str {
        match self {
            Event::MeetingStarted { .. } => "meeting_started",
            Event::MeetingEnded { .. } => "meeting_ended",
            Event::ParticipantWaiting { .. } => "participant_waiting",
            Event::ParticipantJoined { .. } => "participant_joined",
            Event::ParticipantLeft { .. } => "participant_left",
            Event::ChatReceived { .. } => "chat_received",
            Event::IncomingCall { .. } => "incoming_call",
            Event::CallUpdated { .. } => "call_updated",
            Event::ClipReady { .. } => "clip_ready",
            Event::Notice { .. } => "notice",
        }
    }

    fn payload(&self) -> Json {
        match self {
            Event::MeetingStarted { number } | Event::MeetingEnded { number } => {
                Json::object([("number", number.to_json())])
            }
            Event::ParticipantWaiting { number, peer } => Json::object([
                ("number", number.to_json()),
                ("peer", peer.to_json()),
            ]),
            Event::ParticipantJoined {
                number,
                participant,
            } => Json::object([
                ("number", number.to_json()),
                ("participant", participant.to_json()),
            ]),
            Event::ParticipantLeft { number, peer } => Json::object([
                ("number", number.to_json()),
                ("peer", peer.to_json()),
            ]),
            Event::ChatReceived { message } => Json::object([("message", message.to_json())]),
            Event::IncomingCall { call } | Event::CallUpdated { call } => {
                Json::object([("call", call.to_json())])
            }
            Event::ClipReady { clip } => Json::object([("clip", clip.to_json())]),
            Event::Notice { message } => Json::object([("message", Json::string(message))]),
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("event", Json::string(self.name())),
            ("payload", self.payload()),
        ])
    }

    pub fn from_json(value: &Json) -> Result<Event, ProtoError> {
        let name = value.str_field("event")?;
        let payload = value.field("payload")?;
        let number = || -> Result<MeetingNumber, ProtoError> {
            Ok(MeetingNumber::from_json(payload.field("number")?)?)
        };
        Ok(match name {
            "meeting_started" => Event::MeetingStarted { number: number()? },
            "meeting_ended" => Event::MeetingEnded { number: number()? },
            "participant_waiting" => Event::ParticipantWaiting {
                number: number()?,
                peer: ParticipantRef::from_json(payload.field("peer")?)?,
            },
            "participant_joined" => Event::ParticipantJoined {
                number: number()?,
                participant: Participant::from_json(payload.field("participant")?)
                    .map_err(|e| ProtoError::decode(e.to_string()))?,
            },
            "participant_left" => Event::ParticipantLeft {
                number: number()?,
                peer: ParticipantRef::from_json(payload.field("peer")?)?,
            },
            "chat_received" => Event::ChatReceived {
                message: ChatMessage::from_json(payload.field("message")?)
                    .map_err(|e| ProtoError::decode(e.to_string()))?,
            },
            "incoming_call" => Event::IncomingCall {
                call: Call::from_json(payload.field("call")?)
                    .map_err(|e| ProtoError::decode(e.to_string()))?,
            },
            "call_updated" => Event::CallUpdated {
                call: Call::from_json(payload.field("call")?)
                    .map_err(|e| ProtoError::decode(e.to_string()))?,
            },
            "clip_ready" => Event::ClipReady {
                clip: Clip::from_json(payload.field("clip")?)
                    .map_err(|e| ProtoError::decode(e.to_string()))?,
            },
            "notice" => Event::Notice {
                message: payload.str_field("message")?.to_string(),
            },
            other => {
                return Err(ProtoError::decode(format!("unknown event `{other}`")));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zoom_core::call::CallDirection;
    use zoom_core::id::{CallId, UserId};

    #[test]
    fn a_notice_round_trips() {
        let e = Event::Notice {
            message: "the host ended the meeting".into(),
        };
        let json = e.to_json();
        assert_eq!(json.str_field("event").unwrap(), "notice");
        assert_eq!(Event::from_json(&json).unwrap(), e);
    }

    #[test]
    fn a_call_event_round_trips() {
        let call = Call::new(
            CallId::parse("c1").unwrap(),
            UserId::parse("u1").unwrap(),
            "+15551234",
            CallDirection::Inbound,
            0,
        )
        .unwrap();
        let e = Event::IncomingCall { call };
        assert_eq!(Event::from_json(&e.to_json()).unwrap(), e);
    }

    #[test]
    fn an_unknown_event_is_rejected() {
        let json = Json::object([
            ("event", Json::string("boom")),
            ("payload", Json::empty_object()),
        ]);
        assert!(Event::from_json(&json).is_err());
    }
}
