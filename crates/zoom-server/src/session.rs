//! Per-connection session state.

use std::collections::HashSet;
use std::sync::mpsc::Sender;

use zoom_core::id::{MeetingNumber, UserId};
use zoom_proto::Frame;

/// What the server remembers about one open connection.
pub(crate) struct Session {
    /// The account this session is signed in as, once it has logged in.
    pub(crate) user: Option<UserId>,
    /// Meetings this session currently has a joined participant in.
    pub(crate) joined: HashSet<MeetingNumber>,
    /// Where to push replies and events for this connection.
    pub(crate) sink: Sender<Frame>,
}

impl Session {
    pub(crate) fn new(sink: Sender<Frame>) -> Session {
        Session {
            user: None,
            joined: HashSet::new(),
            sink,
        }
    }

    /// The identity this session acts as. A signed-in user acts as their
    /// account; an anonymous guest gets a session-scoped id so it is still
    /// addressable  -  it can be admitted from the waiting room and can send chat.
    pub(crate) fn sender_id(&self, session: u64) -> UserId {
        match &self.user {
            Some(user) => user.clone(),
            None => UserId::parse(&format!("guest-{session}"))
                .expect("a session-scoped guest id is always valid"),
        }
    }
}
