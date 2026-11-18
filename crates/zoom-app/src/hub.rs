//! The signalling hub: per-room member channels and event fan-out.
//!
//! The hub knows about rooms and members, not sockets: a member is an
//! unbounded sender of [`ServerMsg`]. The WebSocket adapter owns the sinks;
//! when a member's socket dies, its sender fails on send and the hub drops
//! it (send attempts fail closed, never block).

use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

// --- the product's signalling vocabulary ------------------------------------
//
// JSON over the WebSocket. Deliberately small: Phase 1 needs roster presence
// and media state. Chat, host controls and reactions are later phases; the
// message enum grows then, without breaking older clients (unknown fields
// are skipped; unknown *types* produce a decode error the adapter reports).

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RosterEntry {
    pub participant_id: String,
    pub name: String,
    /// "host" | "guest"
    pub role: String,
    pub mic_muted: bool,
    pub camera_off: bool,
    /// The mic is down because a host forced it, not because the participant
    /// chose it (ADR-0018). The client needs the distinction: in strict mode
    /// the mic control is not theirs until the host releases it.
    pub host_muted: bool,
}

/// Client → server.
#[derive(Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// This participant's own presence state changed.
    MediaState {
        mic_muted: bool,
        camera_off: bool,
    },
    Ping,
}

/// Server → client.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Sent once, right after the socket is accepted and the join succeeded.
    Joined {
        room_id: String,
        you: RosterEntry,
        roster: Vec<RosterEntry>,
        /// "strict" | "allow" — the room's host-mute policy (ADR-0018).
        mute_mode: String,
        /// Unix seconds: when the room was opened. The meeting clock counts
        /// elapsed time from here, so it survives a reload and a rejoin.
        started_at: u64,
        /// Unix seconds on the server now. Paired with `started_at` so the
        /// client can tick without trusting the browser's clock.
        server_now: u64,
        /// Unix seconds when the plan ends the meeting, or `None` when the
        /// plan has no duration limit. The clock shows no limit in that case.
        ends_at: Option<u64>,
    },
    PeerJoined {
        entry: RosterEntry,
    },
    PeerLeft {
        participant_id: String,
    },
    MediaState {
        participant_id: String,
        mic_muted: bool,
        camera_off: bool,
        /// The mic is down because a host forced it (ADR-0018). `mic_muted`
        /// alone cannot tell a self-mute from a host mute, and the two are
        /// opposite for the participant: one is a choice, the other a rule.
        host_muted: bool,
    },
    /// Host or co-host locked/unlocked the room.
    RoomLocked {
        locked: bool,
    },
    /// A participant's role changed (host transfer, co-host appointment).
    RoleChanged {
        participant_id: String,
        /// "host" | "cohost" | "guest"
        role: String,
    },
    /// A moderator removed this member. The socket closes after it.
    Removed {
        room_id: String,
    },
    /// The server-side deadline is close (sent once).
    ExpiryWarning {
        minutes_left: u64,
    },
    RoomEnded,
    Error {
        code: String,
        message: String,
    },
    Pong,
}

// --- hub ---------------------------------------------------------------------

#[derive(Clone, Default)]
struct RoomChannels {
    members: Vec<(String, mpsc::UnboundedSender<ServerMsg>)>,
}

/// Fan-out for one server process. Cheap to clone; shared across handlers.
#[derive(Clone, Default)]
pub struct Hub {
    rooms: std::sync::Arc<Mutex<HashMap<String, RoomChannels>>>,
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a member's sink for a room. Duplicate registration for the
    /// same participant replaces the old sink (a reconnecting client wins).
    pub fn register(
        &self,
        room_id: &str,
        participant_id: &str,
        tx: mpsc::UnboundedSender<ServerMsg>,
    ) {
        let mut rooms = self.rooms.lock().unwrap();
        let room = rooms.entry(room_id.to_string()).or_default();
        room.members.retain(|(u, _)| u != participant_id);
        room.members.push((participant_id.to_string(), tx));
    }

    pub fn unregister(&self, room_id: &str, participant_id: &str) {
        let mut rooms = self.rooms.lock().unwrap();
        if let Some(room) = rooms.get_mut(room_id) {
            room.members.retain(|(u, _)| u != participant_id);
            if room.members.is_empty() {
                rooms.remove(room_id);
            }
        }
    }

    /// To every member of the room except `except` (a roster update should
    /// not echo to its subject; they got their own `Joined`).
    pub fn broadcast(&self, room_id: &str, except: Option<&str>, msg: ServerMsg) {
        let rooms = self.rooms.lock().unwrap();
        if let Some(room) = rooms.get(room_id) {
            for (participant, tx) in &room.members {
                if Some(participant.as_str()) == except {
                    continue;
                }
                // A failed send means the socket died; the receiver end of the
                // WS loop notices on its own. Do not block the fan-out.
                let _ = tx.send(msg.clone());
            }
        }
    }

    /// Everyone in the room, no exceptions (room-end notices).
    pub fn broadcast_all(&self, room_id: &str, msg: ServerMsg) {
        self.broadcast(room_id, None, msg);
    }

    /// One member's channel, if they still have a live sink. Returns false
    /// when they are not connected (a moderation action on someone whose
    /// socket just died is not an error).
    pub fn send_to(&self, room_id: &str, participant_id: &str, msg: ServerMsg) -> bool {
        let rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get(room_id) else {
            return false;
        };
        match room.members.iter().find(|(u, _)| u == participant_id) {
            Some((_, tx)) => tx.send(msg).is_ok(),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chan() -> (
        mpsc::UnboundedSender<ServerMsg>,
        mpsc::UnboundedReceiver<ServerMsg>,
    ) {
        mpsc::unbounded_channel()
    }

    #[test]
    fn join_broadcast_and_echo_suppression() {
        let hub = Hub::new();
        let (ta, mut ra) = chan();
        let (tb, mut rb) = chan();
        hub.register("r", "a", ta);
        hub.register("r", "b", tb);

        hub.broadcast("r", Some("a"), ServerMsg::Pong);
        assert!(ra.try_recv().is_err(), "echo suppressed for a");
        assert!(matches!(rb.try_recv(), Ok(ServerMsg::Pong)));
    }

    #[test]
    fn reconnect_replaces_the_old_sink() {
        let hub = Hub::new();
        let (t1, mut r1) = chan();
        let (t2, mut r2) = chan();
        hub.register("r", "a", t1);
        hub.register("r", "a", t2); // reconnect

        hub.broadcast_all("r", ServerMsg::Pong);
        assert!(r1.try_recv().is_err(), "old sink dropped on reconnect");
        assert!(matches!(r2.try_recv(), Ok(ServerMsg::Pong)));
    }

    #[test]
    fn unregister_empties_the_room_map() {
        let hub = Hub::new();
        let (t, _) = chan();
        hub.register("r", "a", t);
        hub.unregister("r", "a");
        let (t2, _) = chan();
        hub.register("r", "b", t2);
        hub.unregister("r", "b");
        assert!(!hub.rooms.lock().unwrap().contains_key("r"));
    }

    #[test]
    fn dead_sinks_do_not_block_fanout() {
        let hub = Hub::new();
        let (t, r) = chan();
        hub.register("r", "a", t);
        drop(r); // receiver gone
        let (t2, mut r2) = chan();
        hub.register("r", "b", t2);
        hub.broadcast_all("r", ServerMsg::Pong); // must not panic or block
        assert!(matches!(r2.try_recv(), Ok(ServerMsg::Pong)));
    }

    #[test]
    fn messages_serialize_json() {
        let msg = ServerMsg::Joined {
            room_id: "r".into(),
            you: RosterEntry {
                participant_id: "a".into(),
                name: "Alice".into(),
                role: "host".into(),
                mic_muted: false,
                camera_off: true,
                host_muted: false,
            },
            roster: vec![],
            mute_mode: "strict".into(),
            started_at: 1_700_000_000,
            server_now: 1_700_000_060,
            ends_at: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"joined\""));
        assert!(json.contains("\"started_at\":1700000000"));
        assert!(json.contains("\"server_now\":1700000060"));
        assert!(json.contains("\"ends_at\":null"));
        assert!(json.contains("\"camera_off\":true"));
        assert!(json.contains("\"mute_mode\":\"strict\""));
        // The client-side decode path is exercised in the UI; here the wire
        // shape is pinned so a breaking change is a visible diff.
    }
}
