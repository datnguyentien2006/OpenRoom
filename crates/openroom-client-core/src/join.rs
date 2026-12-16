//! Where the client is in joining, and what went wrong if it stopped.
//!
//! The wire has three steps — create (or look up) a room, `POST .../join` for a
//! credential, then the socket that redeems it — and each can refuse for a
//! reason the user needs stated differently. This module owns the *vocabulary*
//! of those refusals, plus the one invariant that makes the token safe: it is
//! held only inside [`Seated`], and it is a [`Secret`].
//!
//! The refusals are classified from what the server actually sends: an HTTP
//! status, and a sentence written for a person to read. The server is the
//! authority on both, so the client never invents a reason — it either
//! recognises one of the cases below or falls back to showing the server's own
//! sentence. A classification that drifted would then be vaguer, never wrong.

use crate::secret::Secret;

/// "host" | "cohost" | "guest", as the roster carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Host,
    CoHost,
    Guest,
}

impl Role {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "host" => Some(Self::Host),
            "cohost" => Some(Self::CoHost),
            "guest" => Some(Self::Guest),
            _ => None,
        }
    }

    /// Whether this role may moderate: lock, mute, remove, transfer.
    pub fn can_moderate(self) -> bool {
        matches!(self, Self::Host | Self::CoHost)
    }
}

/// A seated participant: the credential and the identity it stands for.
#[derive(Debug)]
pub struct Seated {
    pub room_id: String,
    pub participant_id: String,
    pub display_name: String,
    pub role: Role,
    /// Redacted by its own `Debug`; see [`Secret`].
    pub token: Secret,
}

/// Why the client is no longer — or never was — in a meeting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinFailure {
    /// The server refuses to distinguish "no such room" from "wrong password",
    /// and so does the client: an ID is short enough to guess, and a form that
    /// tells the guesser which half was right is a room-ID oracle.
    WrongRoomOrPassword { server_says: String },
    /// The room exists and is locked to new arrivals.
    Locked { server_says: String },
    /// The meeting is over. Rejoining is not an option; the UI offers "new".
    Ended,
    /// At the plan's participant cap.
    Full { server_says: String },
    /// A moderator removed this participant. The socket closes after it.
    Removed,
    /// Too many attempts from this address; the window is a minute.
    RateLimited { server_says: String },
    /// The server is at its own capacity — not this room's.
    AtCapacity { server_says: String },
    /// The server refused the input itself: a display name it will not accept,
    /// a credential it cannot parse. Shown as-is.
    InvalidInput { server_says: String },
    /// The socket closed after the credential was redeemed.
    Disconnected,
    /// A refusal this client does not know how to name. Shown as the server's
    /// sentence, which is the honest thing: it is what the server decided.
    Refused { server_says: String },
    /// The request never got an answer.
    Network(String),
    /// The server failed. Not the user's problem to solve.
    Server { status: u16, server_says: String },
}

impl JoinFailure {
    /// Classify a refusal. `status` is the HTTP status; `body` is the server's
    /// `{"error": "..."}` sentence, or empty when the body was not JSON.
    ///
    /// The message markers below are the exact sentences `openroom-http`'s join
    /// path sends (`join_refusal`, `room_error`). They are matched only to
    /// *split* 403, which the server uses for all three of locked / removed /
    /// ambiguous; every other case is decided by status alone. An unfamiliar
    /// 403 becomes [`Refused`], so a reworded sentence costs precision, never
    /// correctness.
    pub fn from_refusal(status: u16, body: &str) -> Self {
        let says = body.to_string();
        match status {
            401 => Self::Refused { server_says: says },
            403 => {
                if says.contains("password is wrong") {
                    Self::WrongRoomOrPassword { server_says: says }
                } else if says.contains("locked") {
                    Self::Locked { server_says: says }
                } else if says.contains("removed") {
                    Self::Removed
                } else {
                    Self::Refused { server_says: says }
                }
            }
            409 => Self::Full { server_says: says },
            410 => Self::Ended,
            422 => Self::InvalidInput { server_says: says },
            429 => Self::RateLimited { server_says: says },
            503 => Self::AtCapacity { server_says: says },
            500..=599 => Self::Server {
                status,
                server_says: says,
            },
            _ => Self::Refused { server_says: says },
        }
    }

    /// Whether retrying the same request could succeed without the user
    /// changing anything. Drives the "try again" button: offering it after a
    /// removal or an ended meeting would be a lie.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Network(_) | Self::Disconnected | Self::Server { .. } | Self::RateLimited { .. }
        )
    }

    /// A stable key for the app's message table. The server's own sentence is
    /// still carried in the variants that have one — a key for the heading, the
    /// server's words for the detail.
    pub fn code(&self) -> &'static str {
        match self {
            Self::WrongRoomOrPassword { .. } => "join.wrong_room_or_password",
            Self::Locked { .. } => "join.locked",
            Self::Ended => "join.ended",
            Self::Full { .. } => "join.full",
            Self::Removed => "join.removed",
            Self::RateLimited { .. } => "join.rate_limited",
            Self::AtCapacity { .. } => "join.at_capacity",
            Self::InvalidInput { .. } => "join.invalid_input",
            Self::Disconnected => "join.disconnected",
            Self::Refused { .. } => "join.refused",
            Self::Network(_) => "join.network",
            Self::Server { .. } => "join.server",
        }
    }
}

/// Where a join attempt stands.
#[derive(Debug)]
pub enum JoinPhase {
    /// No attempt in flight: the welcome or pre-join screen.
    Idle,
    /// `POST /api/rooms` (create) or the join call is in flight.
    Joining { room_id: String },
    /// The credential is held and the socket is the next step.
    Seated(Seated),
    /// The attempt stopped. The phase is not "idle" on purpose: the screen
    /// keeps showing why until the user acts.
    Failed(JoinFailure),
    /// Was seated, then left or was disconnected.
    Left(JoinFailure),
}

impl JoinPhase {
    pub fn seated(&self) -> Option<&Seated> {
        match self {
            Self::Seated(s) => Some(s),
            _ => None,
        }
    }

    /// True while a request is in flight, so the UI can disable its buttons.
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Joining { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AMBIGUOUS: &str = "no such room, or the room password is wrong";

    #[test]
    fn the_ambiguous_refusal_stays_ambiguous() {
        let f = JoinFailure::from_refusal(403, AMBIGUOUS);
        assert_eq!(
            f,
            JoinFailure::WrongRoomOrPassword {
                server_says: AMBIGUOUS.into()
            }
        );
        // The client must not add "the room does not exist" anywhere: the
        // variant is the whole story the UI is allowed to tell.
        assert!(!format!("{f:?}").contains("NoSuchRoom"));
    }

    #[test]
    fn locked_and_removed_are_told_apart_from_the_ambiguous_refusal() {
        assert!(matches!(
            JoinFailure::from_refusal(403, "the room is locked"),
            JoinFailure::Locked { .. }
        ));
        assert_eq!(
            JoinFailure::from_refusal(403, "you were removed from this room"),
            JoinFailure::Removed
        );
    }

    #[test]
    fn statuses_carry_their_meaning() {
        assert_eq!(
            JoinFailure::from_refusal(410, "room ended"),
            JoinFailure::Ended
        );
        assert!(matches!(
            JoinFailure::from_refusal(409, "the room is full (cap 20)"),
            JoinFailure::Full { .. }
        ));
        assert!(matches!(
            JoinFailure::from_refusal(429, "too many join attempts"),
            JoinFailure::RateLimited { .. }
        ));
        assert!(matches!(
            JoinFailure::from_refusal(422, "display name too long"),
            JoinFailure::InvalidInput { .. }
        ));
        assert!(matches!(
            JoinFailure::from_refusal(503, "server at capacity"),
            JoinFailure::AtCapacity { .. }
        ));
        assert!(matches!(
            JoinFailure::from_refusal(500, "boom"),
            JoinFailure::Server { status: 500, .. }
        ));
    }

    #[test]
    fn an_unfamiliar_refusal_degrades_to_the_servers_own_words() {
        let f = JoinFailure::from_refusal(403, "something new happened");
        assert_eq!(
            f,
            JoinFailure::Refused {
                server_says: "something new happened".into()
            }
        );
    }

    #[test]
    fn retry_is_offered_only_when_retrying_could_work() {
        assert!(JoinFailure::Network("timed out".into()).is_retryable());
        assert!(JoinFailure::from_refusal(500, "boom").is_retryable());
        assert!(!JoinFailure::from_refusal(403, AMBIGUOUS).is_retryable());
        assert!(!JoinFailure::Ended.is_retryable());
        assert!(!JoinFailure::Removed.is_retryable());
    }

    #[test]
    fn roles_parse_and_moderate() {
        assert_eq!(Role::parse("host"), Some(Role::Host));
        assert_eq!(Role::parse("cohost"), Some(Role::CoHost));
        assert_eq!(Role::parse("guest"), Some(Role::Guest));
        assert_eq!(Role::parse("admin"), None);
        assert!(Role::Host.can_moderate());
        assert!(Role::CoHost.can_moderate());
        assert!(!Role::Guest.can_moderate());
    }

    #[test]
    fn a_seated_session_does_not_print_its_token() {
        let seated = Seated {
            room_id: "abc-123".into(),
            participant_id: "p1".into(),
            display_name: "An".into(),
            role: Role::Guest,
            token: Secret::new("tok_live_secret"),
        };
        let shown = format!("{seated:?}");
        assert!(shown.contains("abc-123"));
        assert!(!shown.contains("tok_live_secret"), "{shown}");
    }
}
