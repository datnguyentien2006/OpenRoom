//! The signalling hub: per-room member channels and event fan-out.
//!
//! The hub knows about rooms and members, not sockets: a member is an
//! unbounded sender of [`ServerMsg`]. The WebSocket adapter owns the sinks;
//! when a member's socket dies, its sender fails on send and the hub drops
//! it (send attempts fail closed, never block).

use std::collections::HashMap;
use std::sync::Mutex;

use tokio::sync::mpsc;

// The product's signalling vocabulary lives in `openroom-proto` (ADR-0023): the
// desktop client speaks the same JSON, and two definitions of it would drift.
// Re-exported here so the server's own paths did not have to change.
pub use openroom_proto::ws::{ClientMsg, RosterEntry, ServerMsg};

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
                hand_raised: false,
                speaking: false,
            },
            roster: vec![],
            mute_mode: "strict".into(),
            started_at: 1_700_000_000,
            server_now: 1_700_000_060,
            ends_at: None,
            share_policy: "host_only".into(),
            presenter_id: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"joined\""));
        assert!(json.contains("\"started_at\":1700000000"));
        assert!(json.contains("\"server_now\":1700000060"));
        assert!(json.contains("\"ends_at\":null"));
        assert!(json.contains("\"camera_off\":true"));
        assert!(json.contains("\"mute_mode\":\"strict\""));
        assert!(json.contains("\"share_policy\":\"host_only\""));
        // The client-side decode path is exercised in the UI; here the wire
        // shape is pinned so a breaking change is a visible diff.
    }
}
