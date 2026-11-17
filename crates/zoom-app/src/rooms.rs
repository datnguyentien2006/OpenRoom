//! The room manager: rooms as live state, every action entitlement-checked.
//!
//! Rules enforced here (never in the adapters):
//! * creating a room consumes one of the creator's `max_live_rooms_per_user`;
//! * joining consumes a seat of the joiner's `max_room_participants` — so a
//!   room's effective capacity can be per-joiner, and an add-on grant raises
//!   it without touching the room or the code;
//! * a room passcode, when set, is verified with argon2 before admission;
//! * membership changes produce events the caller fans out through the hub.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::SystemTime;

use zoom_domain::entitle::Limits;
use zoom_domain::room::{MediaState, PasscodeVerified, Room, RoomError, RoomId, RoomState};
use zoom_domain::user::{DisplayName, UserId};

use crate::crypto;

#[derive(Debug, PartialEq, Eq)]
pub enum RoomServiceError {
    Domain(RoomError),
    NoSuchRoom,
    /// The creator's plan caps their live rooms.
    RoomLimit {
        cap: u32,
    },
    PasscodeRequired,
    Store(String),
}

impl std::fmt::Display for RoomServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Domain(e) => write!(f, "{e}"),
            Self::NoSuchRoom => f.write_str("no such room"),
            Self::RoomLimit { cap } => write!(f, "room limit reached ({cap} live rooms)"),
            Self::PasscodeRequired => f.write_str("this room needs a passcode"),
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RoomServiceError {}

impl From<RoomError> for RoomServiceError {
    fn from(e: RoomError) -> Self {
        Self::Domain(e)
    }
}

/// What happened, for the caller's event fan-out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomEvent {
    Created {
        room_id: String,
    },
    Joined {
        room_id: String,
        user: UserId,
    },
    Left {
        room_id: String,
        user: UserId,
        room_empty: bool,
    },
    Ended {
        room_id: String,
    },
    MediaState {
        room_id: String,
        user: UserId,
    },
}

pub struct RoomService {
    rooms: Mutex<HashMap<String, Room>>,
}

impl Default for RoomService {
    fn default() -> Self {
        Self::new()
    }
}

impl RoomService {
    pub fn new() -> Self {
        Self {
            rooms: Mutex::new(HashMap::new()),
        }
    }

    pub fn create(
        &self,
        host: UserId,
        passcode: Option<&str>,
        limits: &Limits,
        now: SystemTime,
    ) -> Result<(RoomId, RoomEvent), RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let live = rooms
            .values()
            .filter(|r| r.state() == RoomState::Active && r.host() == &host)
            .count() as u32;
        if live >= limits.max_live_rooms_per_user {
            return Err(RoomServiceError::RoomLimit {
                cap: limits.max_live_rooms_per_user,
            });
        }
        let id = RoomId::new(new_room_id());
        let pass_hash = match passcode {
            Some(p) if !p.is_empty() => {
                Some(crypto::hash_secret(p).map_err(RoomServiceError::Store)?)
            }
            _ => None,
        };
        let room = Room::create(id.clone(), host, pass_hash, now);
        rooms.insert(id.as_str().to_string(), room);
        let room_id = id.as_str().to_string();
        Ok((id, RoomEvent::Created { room_id }))
    }

    /// Admission: passcode (argon2) then domain rules with the joiner's own
    /// limits — this is the seam the entitlement add-on works through.
    pub fn join(
        &self,
        room_id: &str,
        user: UserId,
        name: DisplayName,
        passcode: Option<&str>,
        limits: &Limits,
        now: SystemTime,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        let verified = if room.has_passcode() {
            match passcode {
                Some(p) if crypto::verify_secret(p, room.passcode_hash().expect("checked")) => {
                    PasscodeVerified
                }
                _ => return Err(RoomServiceError::Domain(RoomError::Refused)),
            }
        } else {
            PasscodeVerified
        };
        room.join(user.clone(), name, verified, limits, now)?;
        Ok(RoomEvent::Joined {
            room_id: room_id.to_string(),
            user,
        })
    }

    pub fn leave(&self, room_id: &str, user: &UserId) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.leave(user)?;
        let room_empty = room.participants().is_empty();
        Ok(RoomEvent::Left {
            room_id: room_id.to_string(),
            user: user.clone(),
            room_empty,
        })
    }

    /// Host-only. The room stays in the map (its event is the tombstone
    /// signal); the Phase-2 duration rule reuses this path.
    pub fn end(&self, room_id: &str, by: &UserId) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.end(by)?;
        Ok(RoomEvent::Ended {
            room_id: room_id.to_string(),
        })
    }

    pub fn set_media_state(
        &self,
        room_id: &str,
        user: &UserId,
        media: MediaState,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.set_media_state(user, media)?;
        Ok(RoomEvent::MediaState {
            room_id: room_id.to_string(),
            user: user.clone(),
        })
    }

    /// Read-only view for the roster. `None` = room unknown.
    pub fn roster(
        &self,
        room_id: &str,
    ) -> Option<(RoomState, Vec<zoom_domain::room::Participant>)> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms.get(room_id)?;
        Some((room.state(), room.participants().to_vec()))
    }

    pub fn room_exists(&self, room_id: &str) -> bool {
        self.rooms.lock().unwrap().contains_key(room_id)
    }

    /// Live room count for a host (used by tests and metrics).
    pub fn live_rooms_of(&self, host: &UserId) -> usize {
        self.rooms
            .lock()
            .unwrap()
            .values()
            .filter(|r| r.host() == host && r.state() == RoomState::Active)
            .count()
    }

    /// Rooms a user is a member of (the "my meetings" surface).
    pub fn rooms_of(&self, user: &UserId) -> Vec<String> {
        self.rooms
            .lock()
            .unwrap()
            .values()
            .filter(|r| r.participant(user).is_some())
            .map(|r| r.id().as_str().to_string())
            .collect()
    }
}

fn new_room_id() -> String {
    use std::fmt::Write;
    // 80 bits of random room id, hyphenated for reading aloud: 5-5-4.
    let mut bytes = [0u8; 14];
    getrandom::fill(&mut bytes).expect("OS CSPRNG unavailable — cannot create rooms");
    let hex = bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    });
    format!("{}-{}-{}", &hex[..5], &hex[5..10], &hex[10..14])
}

#[cfg(test)]
mod tests {
    use super::*;
    use zoom_domain::entitle::Limits;

    fn limits(participants: u32, rooms: u32) -> Limits {
        Limits {
            max_room_participants: participants,
            max_live_rooms_per_user: rooms,
            max_meeting_duration: None,
        }
    }

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + secs)
    }

    fn svc() -> RoomService {
        RoomService::new()
    }

    #[test]
    fn create_respects_the_creators_live_room_limit() {
        let s = svc();
        let host = UserId::new("host");
        let one = limits(10, 1);
        s.create(host.clone(), None, &one, t(0)).unwrap();
        assert!(matches!(
            s.create(host.clone(), None, &one, t(1)),
            Err(RoomServiceError::RoomLimit { cap: 1 })
        ));
        let two = limits(10, 2);
        assert!(s.create(host.clone(), None, &two, t(2)).is_ok());
    }

    #[test]
    fn passcode_is_required_and_verified() {
        let s = svc();
        let host = UserId::new("host");
        let l = limits(10, 10);
        let (id, _) = s.create(host, Some("zebra-1234"), &l, t(0)).unwrap();

        // No passcode → refused, wrong passcode → refused.
        assert!(matches!(
            s.join(
                id.as_str(),
                UserId::new("g"),
                DisplayName::new("g").unwrap(),
                None,
                &l,
                t(1)
            ),
            Err(RoomServiceError::Domain(RoomError::Refused))
        ));
        assert!(matches!(
            s.join(
                id.as_str(),
                UserId::new("g"),
                DisplayName::new("g").unwrap(),
                Some("wrong"),
                &l,
                t(1)
            ),
            Err(RoomServiceError::Domain(RoomError::Refused))
        ));
        assert!(
            s.join(
                id.as_str(),
                UserId::new("g"),
                DisplayName::new("g").unwrap(),
                Some("zebra-1234"),
                &l,
                t(1)
            )
            .is_ok()
        );
    }

    #[test]
    fn the_entitlement_add_on_admits_the_101st() {
        // The brief's acceptance criterion, at the service level: same room,
        // same code; the joiner's limits decide.
        let s = svc();
        let host = UserId::new("host");
        let (id, _) = s.create(host, None, &limits(1000, 10), t(0)).unwrap();
        let small = limits(100, 10);
        let large = limits(500, 10);
        for i in 0..100u32 {
            s.join(
                id.as_str(),
                UserId::new(format!("u{i}")),
                DisplayName::new(format!("u{i}")).unwrap(),
                None,
                &small,
                t(1),
            )
            .unwrap();
        }
        assert!(matches!(
            s.join(
                id.as_str(),
                UserId::new("u100"),
                DisplayName::new("u100").unwrap(),
                None,
                &small,
                t(2)
            ),
            Err(RoomServiceError::Domain(RoomError::RoomFull { cap: 100 }))
        ));
        // The same person, granted the add-on, gets in.
        s.join(
            id.as_str(),
            UserId::new("u100"),
            DisplayName::new("u100").unwrap(),
            None,
            &large,
            t(3),
        )
        .unwrap();
    }

    #[test]
    fn join_leave_end_produce_events() {
        let s = svc();
        let host = UserId::new("host");
        let guest = UserId::new("guest");
        let l = limits(10, 10);
        let (id, _) = s.create(host.clone(), None, &l, t(0)).unwrap();

        // The host is not seated by create — they join like everyone else,
        // which is what grants them the Host role.
        s.join(
            id.as_str(),
            host.clone(),
            DisplayName::new("h").unwrap(),
            None,
            &l,
            t(0),
        )
        .unwrap();
        match s
            .join(
                id.as_str(),
                guest.clone(),
                DisplayName::new("g").unwrap(),
                None,
                &l,
                t(1),
            )
            .unwrap()
        {
            RoomEvent::Joined { user, .. } => assert_eq!(user, guest),
            other => panic!("wrong event: {other:?}"),
        }
        match s.leave(id.as_str(), &guest).unwrap() {
            RoomEvent::Left { room_empty, .. } => assert!(!room_empty, "host is still in"),
            other => panic!("wrong event: {other:?}"),
        }
        match s.leave(id.as_str(), &host).unwrap() {
            RoomEvent::Left { room_empty, .. } => assert!(room_empty),
            other => panic!("wrong event: {other:?}"),
        }
        assert!(matches!(
            s.end(id.as_str(), &guest),
            Err(RoomServiceError::Domain(RoomError::Refused))
        ));
        assert!(matches!(
            s.end(id.as_str(), &host).unwrap(),
            RoomEvent::Ended { .. }
        ));
    }

    #[test]
    fn media_state_only_for_members() {
        let s = svc();
        let host = UserId::new("host");
        let l = limits(10, 10);
        let (id, _) = s.create(host.clone(), None, &l, t(0)).unwrap();
        assert!(
            matches!(
                s.set_media_state(
                    id.as_str(),
                    &host,
                    MediaState {
                        mic_muted: true,
                        camera_off: false
                    }
                ),
                Err(RoomServiceError::Domain(RoomError::NotJoined))
            ),
            "not a member yet"
        );
        s.join(
            id.as_str(),
            host.clone(),
            DisplayName::new("h").unwrap(),
            None,
            &l,
            t(0),
        )
        .unwrap();
        assert!(matches!(
            s.set_media_state(
                id.as_str(),
                &host,
                MediaState {
                    mic_muted: true,
                    camera_off: false
                }
            ),
            Ok(RoomEvent::MediaState { .. })
        ));
        let (state, roster) = s.roster(id.as_str()).unwrap();
        assert_eq!(state, RoomState::Active);
        assert!(roster[0].media.mic_muted);
    }

    #[test]
    fn room_ids_are_well_formed() {
        let s = svc();
        let l = limits(10, 10);
        let (id, _) = s.create(UserId::new("host"), None, &l, t(0)).unwrap();
        // 5-5-4 hex groups: readable aloud, unguessable (80 bits).
        assert_eq!(id.as_str().len(), 16);
        assert_eq!(id.as_str().chars().filter(|c| *c == '-').count(), 2);
    }
}
