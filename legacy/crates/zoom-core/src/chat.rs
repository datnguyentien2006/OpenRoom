//! In-meeting chat.
//!
//! This is the `us.zoom.zmeetingmsg` shape: every message belongs to one meeting,
//! is authored by one participant, and is either broadcast to the room or sent
//! to a single other participant.

use zoom_json::Json;

use crate::error::CoreError;
use crate::id::{validate_chat_body, MeetingNumber, MessageId, UserId};

/// Who a message is addressed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatTarget {
    /// Everyone in the meeting.
    Everyone,
    /// One other participant.
    Direct(UserId),
}

impl ChatTarget {
    pub fn to_json(&self) -> Json {
        match self {
            ChatTarget::Everyone => Json::object([("kind", Json::string("everyone"))]),
            ChatTarget::Direct(id) => Json::object([
                ("kind", Json::string("direct")),
                ("user", id.to_json()),
            ]),
        }
    }

    pub fn from_json(value: &Json) -> Result<ChatTarget, CoreError> {
        match value.str_field("kind")? {
            "everyone" => Ok(ChatTarget::Everyone),
            "direct" => Ok(ChatTarget::Direct(UserId::from_json(value.field("user")?)?)),
            other => Err(CoreError::invalid(format!("unknown chat target `{other}`"))),
        }
    }
}

/// One chat message inside a meeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: MessageId,
    pub meeting: MeetingNumber,
    pub sender: UserId,
    pub sender_name: String,
    pub target: ChatTarget,
    pub body: String,
    pub sent_at: i64,
    /// Set when a moderator removes the message.
    pub retracted: bool,
}

impl ChatMessage {
    pub fn new(
        id: MessageId,
        meeting: MeetingNumber,
        sender: UserId,
        sender_name: &str,
        target: ChatTarget,
        body: &str,
        sent_at: i64,
    ) -> Result<ChatMessage, CoreError> {
        Ok(ChatMessage {
            id,
            meeting,
            sender,
            sender_name: sender_name.to_string(),
            target,
            body: validate_chat_body(body)?,
            sent_at,
            retracted: false,
        })
    }

    /// Whether `viewer` may see this message.
    pub fn visible_to(&self, viewer: &UserId) -> bool {
        if self.retracted {
            return false;
        }
        match &self.target {
            ChatTarget::Everyone => true,
            ChatTarget::Direct(peer) => peer == viewer || &self.sender == viewer,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("id", self.id.to_json()),
            ("meeting", self.meeting.to_json()),
            ("sender", self.sender.to_json()),
            ("sender_name", Json::string(&self.sender_name)),
            ("target", self.target.to_json()),
            ("body", Json::string(&self.body)),
            ("sent_at", Json::Int(self.sent_at)),
            ("retracted", Json::Bool(self.retracted)),
        ])
    }

    pub fn from_json(value: &Json) -> Result<ChatMessage, CoreError> {
        Ok(ChatMessage {
            id: MessageId::from_json(value.field("id")?)?,
            meeting: MeetingNumber::from_json(value.field("meeting")?)?,
            sender: UserId::from_json(value.field("sender")?)?,
            sender_name: value.str_field("sender_name")?.to_string(),
            target: ChatTarget::from_json(value.field("target")?)?,
            body: validate_chat_body(value.str_field("body")?)?,
            sent_at: value.i64_field("sent_at")?,
            retracted: value.bool_field("retracted")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(target: ChatTarget) -> ChatMessage {
        ChatMessage::new(
            MessageId::parse("m1").unwrap(),
            MeetingNumber::new(123_456_789).unwrap(),
            UserId::parse("ann").unwrap(),
            "Ann",
            target,
            "hello",
            10,
        )
        .unwrap()
    }

    #[test]
    fn broadcast_is_visible_to_all_direct_only_to_the_pair() {
        let m = msg(ChatTarget::Direct(UserId::parse("bob").unwrap()));
        assert!(m.visible_to(&UserId::parse("ann").unwrap()));
        assert!(m.visible_to(&UserId::parse("bob").unwrap()));
        assert!(!m.visible_to(&UserId::parse("eve").unwrap()));

        let all = msg(ChatTarget::Everyone);
        assert!(all.visible_to(&UserId::parse("eve").unwrap()));
    }

    #[test]
    fn a_retracted_message_is_invisible() {
        let mut m = msg(ChatTarget::Everyone);
        m.retracted = true;
        assert!(!m.visible_to(&UserId::parse("bob").unwrap()));
    }

    #[test]
    fn bodies_are_validated_and_trimmed() {
        let m = ChatMessage::new(
            MessageId::parse("m2").unwrap(),
            MeetingNumber::new(123_456_789).unwrap(),
            UserId::parse("ann").unwrap(),
            "Ann",
            ChatTarget::Everyone,
            "  hi there  \n",
            1,
        )
        .unwrap();
        assert_eq!(m.body, "  hi there");
        assert!(ChatMessage::new(
            MessageId::parse("m3").unwrap(),
            MeetingNumber::new(123_456_789).unwrap(),
            UserId::parse("ann").unwrap(),
            "Ann",
            ChatTarget::Everyone,
            "   ",
            1
        )
        .is_err());
    }

    #[test]
    fn json_round_trips() {
        let m = msg(ChatTarget::Direct(UserId::parse("bob").unwrap()));
        assert_eq!(ChatMessage::from_json(&m.to_json()).unwrap(), m);
    }
}
