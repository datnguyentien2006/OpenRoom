//! Phone calls.
//!
//! The `us.zoom.zphone` subsystem is a SIP stack plus the `zpbx` private-branch
//! call model. This module models the call record and its state machine, which
//! is what the PBX server has to track; the SIP signalling itself belongs to the
//! transport layer and is out of scope for the domain.

use zoom_json::Json;

use crate::error::CoreError;
use crate::id::{CallId, UserId};

/// Which side placed the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallDirection {
    Inbound,
    Outbound,
}

impl CallDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            CallDirection::Inbound => "inbound",
            CallDirection::Outbound => "outbound",
        }
    }

    pub fn parse(text: &str) -> Result<CallDirection, CoreError> {
        match text {
            "inbound" => Ok(CallDirection::Inbound),
            "outbound" => Ok(CallDirection::Outbound),
            other => Err(CoreError::invalid(format!("unknown call direction `{other}`"))),
        }
    }
}

/// Where a call has reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallState {
    /// Placed or received, not yet connected.
    Ringing,
    /// Media is flowing.
    Connected,
    /// Finished after being connected.
    Ended,
    /// Never answered.
    Missed,
    /// The callee rejected it.
    Declined,
    /// Handed to another extension.
    Transferred,
}

impl CallState {
    pub fn as_str(self) -> &'static str {
        match self {
            CallState::Ringing => "ringing",
            CallState::Connected => "connected",
            CallState::Ended => "ended",
            CallState::Missed => "missed",
            CallState::Declined => "declined",
            CallState::Transferred => "transferred",
        }
    }

    pub fn parse(text: &str) -> Result<CallState, CoreError> {
        match text {
            "ringing" => Ok(CallState::Ringing),
            "connected" => Ok(CallState::Connected),
            "ended" => Ok(CallState::Ended),
            "missed" => Ok(CallState::Missed),
            "declined" => Ok(CallState::Declined),
            "transferred" => Ok(CallState::Transferred),
            other => Err(CoreError::invalid(format!("unknown call state `{other}`"))),
        }
    }

    /// A call in a terminal state will not change again.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            CallState::Ended | CallState::Missed | CallState::Declined | CallState::Transferred
        )
    }
}

/// One phone call between a Zoom user and a dialled endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub id: CallId,
    /// The account placing or receiving the call.
    pub user: UserId,
    /// The extension or PSTN number on the other end.
    pub peer_number: String,
    /// Display name of the other end, once known.
    pub peer_name: Option<String>,
    pub direction: CallDirection,
    pub state: CallState,
    pub created_at: i64,
    pub connected_at: Option<i64>,
    pub ended_at: Option<i64>,
    /// Recording in progress or completed.
    pub recording: bool,
    /// Where the call was transferred to, when `state` is `Transferred`.
    pub transferred_to: Option<String>,
}

impl Call {
    pub fn new(
        id: CallId,
        user: UserId,
        peer_number: &str,
        direction: CallDirection,
        created_at: i64,
    ) -> Result<Call, CoreError> {
        let peer = peer_number.trim();
        if peer.is_empty() || peer.len() > 32 {
            return Err(CoreError::invalid("the peer number is empty or too long"));
        }
        Ok(Call {
            id,
            user,
            peer_number: peer.to_string(),
            peer_name: None,
            direction,
            state: CallState::Ringing,
            created_at,
            connected_at: None,
            ended_at: None,
            recording: false,
            transferred_to: None,
        })
    }

    pub fn connect(&mut self, now: i64) -> Result<(), CoreError> {
        match self.state {
            CallState::Ringing => {
                self.state = CallState::Connected;
                self.connected_at = Some(now);
                Ok(())
            }
            CallState::Connected => Ok(()),
            other => Err(CoreError::conflict(format!(
                "cannot connect a call that is {}",
                other.as_str()
            ))),
        }
    }

    /// Hang up. A ringing call that is never answered becomes a missed call.
    pub fn hang_up(&mut self, now: i64) -> Result<(), CoreError> {
        match self.state {
            CallState::Ringing => {
                self.state = CallState::Missed;
                self.ended_at = Some(now);
                Ok(())
            }
            CallState::Connected => {
                self.state = CallState::Ended;
                self.ended_at = Some(now);
                Ok(())
            }
            other if other.is_terminal() => Ok(()),
            other => Err(CoreError::conflict(format!(
                "cannot hang up a call that is {}",
                other.as_str()
            ))),
        }
    }

    pub fn decline(&mut self, now: i64) -> Result<(), CoreError> {
        if self.state != CallState::Ringing {
            return Err(CoreError::conflict("only a ringing call can be declined"));
        }
        self.state = CallState::Declined;
        self.ended_at = Some(now);
        Ok(())
    }

    pub fn transfer(&mut self, to: &str, now: i64) -> Result<(), CoreError> {
        let target = to.trim();
        if target.is_empty() {
            return Err(CoreError::invalid("a transfer needs a target"));
        }
        if self.state != CallState::Connected {
            return Err(CoreError::conflict("only a connected call can be transferred"));
        }
        self.state = CallState::Transferred;
        self.transferred_to = Some(target.to_string());
        self.ended_at = Some(now);
        Ok(())
    }

    /// How long the call ran, in milliseconds, or `None` if it never connected.
    pub fn talk_duration_millis(&self, now: i64) -> Option<i64> {
        let start = self.connected_at?;
        let end = self.ended_at.unwrap_or(now);
        Some(end.saturating_sub(start))
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("id", self.id.to_json()),
            ("user", self.user.to_json()),
            ("peer_number", Json::string(&self.peer_number)),
            ("peer_name", self.peer_name.clone().into()),
            ("direction", Json::string(self.direction.as_str())),
            ("state", Json::string(self.state.as_str())),
            ("created_at", Json::Int(self.created_at)),
            ("connected_at", self.connected_at.into()),
            ("ended_at", self.ended_at.into()),
            ("recording", Json::Bool(self.recording)),
            ("transferred_to", self.transferred_to.clone().into()),
        ])
    }

    pub fn from_json(value: &Json) -> Result<Call, CoreError> {
        Ok(Call {
            id: CallId::from_json(value.field("id")?)?,
            user: UserId::from_json(value.field("user")?)?,
            peer_number: value.str_field("peer_number")?.to_string(),
            peer_name: value.opt_str_field("peer_name")?.map(str::to_string),
            direction: CallDirection::parse(value.str_field("direction")?)?,
            state: CallState::parse(value.str_field("state")?)?,
            created_at: value.i64_field("created_at")?,
            connected_at: value.get("connected_at").and_then(Json::as_i64),
            ended_at: value.get("ended_at").and_then(Json::as_i64),
            recording: value.bool_field("recording")?,
            transferred_to: value.opt_str_field("transferred_to")?.map(str::to_string),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call() -> Call {
        Call::new(
            CallId::parse("c1").unwrap(),
            UserId::parse("u1").unwrap(),
            "+15551234",
            CallDirection::Outbound,
            0,
        )
        .unwrap()
    }

    #[test]
    fn an_unanswered_call_is_a_missed_call() {
        let mut c = call();
        c.hang_up(10).unwrap();
        assert_eq!(c.state, CallState::Missed);
        assert_eq!(c.talk_duration_millis(20), None);
    }

    #[test]
    fn connect_hang_up_and_talk_duration() {
        let mut c = call();
        c.connect(5).unwrap();
        assert_eq!(c.state, CallState::Connected);
        c.hang_up(25).unwrap();
        assert_eq!(c.state, CallState::Ended);
        assert_eq!(c.talk_duration_millis(99), Some(20));
        assert!(c.connect(30).is_err());
    }

    #[test]
    fn decline_and_transfer_have_strict_preconditions() {
        let mut c = call();
        c.decline(1).unwrap();
        assert_eq!(c.state, CallState::Declined);

        let mut c2 = call();
        assert!(c2.transfer("2001", 1).is_err()); // not connected yet
        c2.connect(1).unwrap();
        c2.transfer("2001", 2).unwrap();
        assert_eq!(c2.state, CallState::Transferred);
        assert_eq!(c2.transferred_to.as_deref(), Some("2001"));
    }

    #[test]
    fn json_round_trips() {
        let mut c = call();
        c.connect(1).unwrap();
        c.recording = true;
        assert_eq!(Call::from_json(&c.to_json()).unwrap(), c);
    }

    #[test]
    fn peer_number_is_required() {
        assert!(Call::new(
            CallId::parse("c2").unwrap(),
            UserId::parse("u1").unwrap(),
            "   ",
            CallDirection::Inbound,
            0
        )
        .is_err());
    }
}
