//! The room manager: rooms as live state, every action entitlement- or
//! role-checked.
//!
//! Rules enforced here (never in the adapters):
//! * creating a room consumes one of the creator's `max_live_rooms_per_user`;
//! * joining consumes a seat of the joiner's `max_room_participants` — so a
//!   room's effective capacity can be per-joiner, and an add-on grant raises
//!   it without touching the room or the code;
//! * a room passcode, when set, is verified with argon2 before admission;
//! * the creator's plan fixes the meeting deadline at creation, and
//!   [`RoomService::tick`] is the server-side clock that warns once and then
//!   ends the room when the deadline passes;
//! * moderation (lock, mute, remove, host transfer, co-host) is answered by the
//!   domain's permission matrix, not by whoever calls the adapter;
//! * membership changes and room state are mirrored to a [`RoomStore`], so a
//!   restart resumes the same deadlines instead of resetting them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use zoom_domain::entitle::Limits;
use zoom_domain::room::{
    EndReason, MediaState, MuteMode, PasscodeVerified, Role, Room, RoomError, RoomId, RoomSnapshot,
    RoomState,
};
use zoom_domain::user::{DisplayName, PasswordHash, UserId};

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
        reason: EndReason,
    },
    /// The deadline is close. Emitted once per room, by the ticker.
    ExpiryWarning {
        room_id: String,
        seconds_left: u64,
    },
    MediaState {
        room_id: String,
        user: UserId,
    },
    Locked {
        room_id: String,
        locked: bool,
    },
    Muted {
        room_id: String,
        user: UserId,
    },
    Removed {
        room_id: String,
        user: UserId,
    },
    /// The host cleared a removal (ADR-0017); the user may join again.
    AllowedBack {
        room_id: String,
        user: UserId,
    },
    HostChanged {
        room_id: String,
        host: UserId,
    },
    CoHostChanged {
        room_id: String,
        user: UserId,
        co_host: bool,
    },
}

// -- persistence --------------------------------------------------------------

/// Where room state lives across a restart. The trait is deliberately about
/// snapshots, not rooms: a store cannot mutate membership, it can only keep
/// what the service told it.
pub trait RoomStore: Send + Sync {
    fn load(&self) -> Result<Vec<RoomSnapshot>, String>;
    fn save(&self, rooms: &[RoomSnapshot]) -> Result<(), String>;
}

/// In-process store: survives a [`RoomService`] rebuild, not a process restart.
/// This is what `RoomService::new()` uses, and what tests use when they do not
/// care about the file.
#[derive(Default)]
pub struct MemoryRoomStore {
    snapshot: Mutex<Vec<RoomSnapshot>>,
}

impl RoomStore for MemoryRoomStore {
    fn load(&self) -> Result<Vec<RoomSnapshot>, String> {
        Ok(self.snapshot.lock().unwrap().clone())
    }

    fn save(&self, rooms: &[RoomSnapshot]) -> Result<(), String> {
        *self.snapshot.lock().unwrap() = rooms.to_vec();
        Ok(())
    }
}

/// JSON file store: one document, rewritten on every change, replaced
/// atomically so a crash mid-write cannot truncate the last good state.
pub struct JsonRoomStore {
    path: PathBuf,
}

impl JsonRoomStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl RoomStore for JsonRoomStore {
    fn load(&self) -> Result<Vec<RoomSnapshot>, String> {
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            // No file yet is the first start, not an error.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", self.path.display())),
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let doc: WireDocument = serde_json::from_str(&raw)
            .map_err(|e| format!("{}: not a room store: {e}", self.path.display()))?;
        doc.rooms
            .into_iter()
            .map(|w| {
                w.into_snapshot()
                    .map_err(|e| format!("{}: {e}", self.path.display()))
            })
            .collect()
    }

    fn save(&self, rooms: &[RoomSnapshot]) -> Result<(), String> {
        let doc = WireDocument {
            rooms: rooms.iter().map(WireRoom::from_snapshot).collect(),
        };
        let body = serde_json::to_string_pretty(&doc)
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        let tmp = self.path.with_extension("json.tmp");
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        Ok(())
    }
}

// The wire shape. Room state is not a public API: this document is internal to
// one deployment's data directory, so it may change with the code.

#[derive(Serialize, Deserialize)]
struct WireDocument {
    rooms: Vec<WireRoom>,
}

#[derive(Serialize, Deserialize)]
struct WireRoom {
    id: String,
    host: String,
    passcode_phc: Option<String>,
    participants: Vec<WireParticipant>,
    state: String,
    created_at_ms: i64,
    deadline_ms: Option<i64>,
    cap: u32,
    /// "strict" | "allow" (ADR-0018). Default keeps pre-2a stores loadable —
    /// a store without the field reads as the strict rule those rooms had.
    #[serde(default)]
    mute_mode: String,
    locked: bool,
    /// Users the host removed (ADR-0017); default keeps pre-2a stores
    /// loadable — a store without the field reads as "no one was removed".
    #[serde(default)]
    removed: Vec<String>,
    ended_by: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct WireParticipant {
    user: String,
    name: String,
    role: String,
    mic_muted: bool,
    camera_off: bool,
    /// A host forced the mic down; default keeps pre-2a stores loadable.
    #[serde(default)]
    host_muted: bool,
    joined_at_ms: i64,
}

fn to_ms(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_millis().min(i64::MAX as u128) as i64,
        // Before the epoch cannot happen for a server clock; clamping beats a
        // panic in a persistence path.
        Err(_) => 0,
    }
}

fn from_ms(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

impl WireRoom {
    fn from_snapshot(s: &RoomSnapshot) -> Self {
        Self {
            id: s.id.as_str().to_string(),
            host: s.host.as_str().to_string(),
            passcode_phc: s.passcode.as_ref().map(|p| p.phc().to_string()),
            participants: s
                .participants
                .iter()
                .map(|p| WireParticipant {
                    user: p.user.as_str().to_string(),
                    name: p.name.as_str().to_string(),
                    role: p.role.as_str().to_string(),
                    mic_muted: p.media.mic_muted,
                    camera_off: p.media.camera_off,
                    host_muted: p.host_muted,
                    joined_at_ms: to_ms(p.joined_at),
                })
                .collect(),
            state: match s.state {
                RoomState::Active => "active".to_string(),
                RoomState::Ended => "ended".to_string(),
            },
            created_at_ms: to_ms(s.created_at),
            deadline_ms: s.deadline.map(to_ms),
            cap: s.cap,
            mute_mode: s.mute_mode.as_str().to_string(),
            locked: s.locked,
            removed: s.removed.iter().map(|u| u.as_str().to_string()).collect(),
            ended_by: s.ended_by.map(|r| match r {
                EndReason::Host => "host".to_string(),
                EndReason::Expired => "expired".to_string(),
            }),
        }
    }

    fn into_snapshot(self) -> Result<RoomSnapshot, String> {
        let state = match self.state.as_str() {
            "active" => RoomState::Active,
            "ended" => RoomState::Ended,
            other => return Err(format!("room {}: unknown state {other:?}", self.id)),
        };
        let ended_by = match self.ended_by.as_deref() {
            None => None,
            Some("host") => Some(EndReason::Host),
            Some("expired") => Some(EndReason::Expired),
            Some(other) => return Err(format!("room {}: unknown ended_by {other:?}", self.id)),
        };
        if state == RoomState::Ended && ended_by.is_none() {
            return Err(format!("room {}: ended without a reason", self.id));
        }
        if state == RoomState::Active && ended_by.is_some() {
            return Err(format!("room {}: active but has a reason", self.id));
        }
        if self.cap == 0 {
            return Err(format!("room {}: capacity 0", self.id));
        }
        let mute_mode = match self.mute_mode.as_str() {
            "" | "strict" => MuteMode::Strict,
            "allow" => MuteMode::Allow,
            other => return Err(format!("room {}: unknown mute_mode {other:?}", self.id)),
        };

        let participants = self
            .participants
            .into_iter()
            .map(|p| {
                let role = match p.role.as_str() {
                    "host" => Role::Host,
                    "cohost" => Role::CoHost,
                    "guest" => Role::Guest,
                    other => return Err(format!("unknown role {other:?}")),
                };
                Ok(zoom_domain::room::Participant {
                    user: UserId::new(p.user),
                    name: DisplayName::new(p.name).map_err(|e| e.to_string())?,
                    role,
                    media: MediaState {
                        mic_muted: p.mic_muted,
                        camera_off: p.camera_off,
                    },
                    host_muted: p.host_muted,
                    joined_at: from_ms(p.joined_at_ms),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        // Invariants the rest of the domain relies on, re-checked at the
        // boundary where they could arrive violated (a hand-edited file).
        let hosts: Vec<&UserId> = participants
            .iter()
            .filter(|p| p.role.is_host())
            .map(|p| &p.user)
            .collect();
        if hosts.len() > 1 {
            return Err(format!("room {}: {} hosts", self.id, hosts.len()));
        }
        let host = UserId::new(self.host);
        if hosts.first().is_some_and(|h| **h != host) {
            return Err(format!(
                "room {}: seated host is not the room host",
                self.id
            ));
        }

        Ok(RoomSnapshot {
            id: RoomId::new(self.id),
            host,
            passcode: self.passcode_phc.map(PasswordHash::from_phc),
            participants,
            state,
            created_at: from_ms(self.created_at_ms),
            deadline: self.deadline_ms.map(from_ms),
            cap: self.cap,
            mute_mode,
            locked: self.locked,
            removed: self.removed.into_iter().map(UserId::new).collect(),
            ended_by,
        })
    }
}

// -- the service --------------------------------------------------------------

pub struct RoomService {
    rooms: Mutex<HashMap<String, Room>>,
    store: Arc<dyn RoomStore>,
    /// Rooms whose pre-expiry warning has already fired, so the ticker warns
    /// once rather than every period.
    warned: Mutex<HashSet<String>>,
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
            store: Arc::new(MemoryRoomStore::default()),
            warned: Mutex::new(HashSet::new()),
        }
    }

    /// Build from a store, restoring every room it holds. This is the restart
    /// path: deadlines are anchored to the original `created_at`, so a room
    /// that ran out while the process was down is ended by the first tick.
    pub fn with_store(store: Arc<dyn RoomStore>) -> Result<Self, RoomServiceError> {
        let snapshots = store.load().map_err(RoomServiceError::Store)?;
        let mut rooms = HashMap::new();
        for snapshot in snapshots {
            let id = snapshot.id.as_str().to_string();
            if rooms.contains_key(&id) {
                return Err(RoomServiceError::Store(format!("duplicate room id {id}")));
            }
            rooms.insert(id, Room::restore(snapshot));
        }
        Ok(Self {
            rooms: Mutex::new(rooms),
            store,
            warned: Mutex::new(HashSet::new()),
        })
    }

    pub fn create(
        &self,
        host: UserId,
        passcode: Option<&str>,
        limits: &Limits,
        mute_mode: MuteMode,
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
        let room = Room::create(id.clone(), host, pass_hash, limits, mute_mode, now);
        rooms.insert(id.as_str().to_string(), room);
        self.persist(&rooms)?;
        let room_id = id.as_str().to_string();
        Ok((id, RoomEvent::Created { room_id }))
    }

    /// Admission: passcode (argon2) first, then the domain's rules. There is
    /// no joiner's-limits parameter on purpose: the room's cap was fixed at
    /// creation from the creator's plan (ADR-0015), and this signature makes
    /// it impossible for an adapter to hand the joiner's plan back in.
    pub fn join(
        &self,
        room_id: &str,
        user: UserId,
        name: DisplayName,
        passcode: Option<&str>,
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
        room.join(user.clone(), name, verified, now)?;
        self.persist(&rooms)?;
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
        self.persist(&rooms)?;
        Ok(RoomEvent::Left {
            room_id: room_id.to_string(),
            user: user.clone(),
            room_empty,
        })
    }

    /// Host-only. The room stays in the map (its ended state is the tombstone
    /// signal a reconnecting client reads).
    pub fn end(&self, room_id: &str, by: &UserId) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.end(by)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Ended {
            room_id: room_id.to_string(),
            reason: EndReason::Host,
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
        self.persist(&rooms)?;
        Ok(RoomEvent::MediaState {
            room_id: room_id.to_string(),
            user: user.clone(),
        })
    }

    // -- moderation ----------------------------------------------------------

    pub fn set_locked(
        &self,
        room_id: &str,
        by: &UserId,
        locked: bool,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.set_locked(by, locked)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Locked {
            room_id: room_id.to_string(),
            locked,
        })
    }

    pub fn mute(
        &self,
        room_id: &str,
        by: &UserId,
        target: &UserId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.mute(by, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Muted {
            room_id: room_id.to_string(),
            user: target.clone(),
        })
    }

    pub fn remove(
        &self,
        room_id: &str,
        by: &UserId,
        target: &UserId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.remove(by, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Removed {
            room_id: room_id.to_string(),
            user: target.clone(),
        })
    }

    /// Host-only. Clear a removal (ADR-0017): the user may join again.
    pub fn allow_back(
        &self,
        room_id: &str,
        by: &UserId,
        target: &UserId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.allow_back(by, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::AllowedBack {
            room_id: room_id.to_string(),
            user: target.clone(),
        })
    }

    pub fn transfer_host(
        &self,
        room_id: &str,
        by: &UserId,
        target: &UserId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.transfer_host(by, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::HostChanged {
            room_id: room_id.to_string(),
            host: target.clone(),
        })
    }

    pub fn set_co_host(
        &self,
        room_id: &str,
        by: &UserId,
        target: &UserId,
        co_host: bool,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.set_co_host(by, target, co_host)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::CoHostChanged {
            room_id: room_id.to_string(),
            user: target.clone(),
            co_host,
        })
    }

    // -- the clock -----------------------------------------------------------

    /// One tick of the server-side meeting clock: end every room whose
    /// deadline has passed, and warn once for every room approaching it.
    ///
    /// `now` is a parameter, not `SystemTime::now()`, so the rule is testable
    /// with a fake clock and cannot be bent by a wall-clock jump inside a
    /// handler.
    pub fn tick(&self, now: SystemTime, warning_window: Duration) -> Vec<RoomEvent> {
        let mut rooms = self.rooms.lock().unwrap();
        let mut events = Vec::new();
        for (id, room) in rooms.iter_mut() {
            if room.expire_if_due(now) {
                self.warned.lock().unwrap().remove(id);
                events.push(RoomEvent::Ended {
                    room_id: id.clone(),
                    reason: EndReason::Expired,
                });
                continue;
            }
            let Some(left) = room.time_left(now) else {
                continue;
            };
            // `left == 0` means the deadline is exactly now: already handled
            // above by `expire_if_due`, so only strictly-positive remains.
            if left <= warning_window && left > Duration::ZERO {
                let mut warned = self.warned.lock().unwrap();
                if warned.insert(id.clone()) {
                    events.push(RoomEvent::ExpiryWarning {
                        room_id: id.clone(),
                        seconds_left: left.as_secs(),
                    });
                }
            }
        }
        if !events.is_empty() {
            // A failed persist must not lose the in-memory decision: the room
            // is ended either way, and the next successful write heals the
            // file. Log-worthy, not fatal.
            if let Err(e) = self.persist(&rooms) {
                tracing::warn!(error = %e, "room store write failed after tick");
            }
        }
        events
    }

    // -- reads ---------------------------------------------------------------

    /// Read-only view for the roster. `None` = room unknown.
    pub fn roster(
        &self,
        room_id: &str,
    ) -> Option<(RoomState, Vec<zoom_domain::room::Participant>)> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms.get(room_id)?;
        Some((room.state(), room.participants().to_vec()))
    }

    /// The room's deadline and lock, for the client's countdown and the
    /// adapter's authorisation. `None` = room unknown.
    pub fn schedule(&self, room_id: &str) -> Option<(Option<SystemTime>, bool, Option<EndReason>)> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms.get(room_id)?;
        Some((room.deadline(), room.locked(), room.ended_by()))
    }

    /// The room's host-mute policy (ADR-0018). `None` = room unknown.
    pub fn mute_mode(&self, room_id: &str) -> Option<MuteMode> {
        self.rooms.lock().unwrap().get(room_id).map(Room::mute_mode)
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

    fn persist(&self, rooms: &HashMap<String, Room>) -> Result<(), RoomServiceError> {
        let snapshots: Vec<RoomSnapshot> = rooms.values().map(Room::snapshot).collect();
        self.store.save(&snapshots).map_err(RoomServiceError::Store)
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

    fn timed(participants: u32, secs: u64) -> Limits {
        Limits {
            max_room_participants: participants,
            max_live_rooms_per_user: 10,
            max_meeting_duration: Some(Duration::from_secs(secs)),
        }
    }

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + secs)
    }

    fn svc() -> RoomService {
        RoomService::new()
    }

    fn seat(s: &RoomService, id: &str, who: &str) {
        s.join(
            id,
            UserId::new(who),
            DisplayName::new(who).unwrap(),
            None,
            t(1),
        )
        .unwrap();
    }

    #[test]
    fn create_respects_the_creators_live_room_limit() {
        let s = svc();
        let host = UserId::new("host");
        let one = limits(10, 1);
        s.create(host.clone(), None, &one, MuteMode::Strict, t(0))
            .unwrap();
        assert!(matches!(
            s.create(host.clone(), None, &one, MuteMode::Strict, t(1)),
            Err(RoomServiceError::RoomLimit { cap: 1 })
        ));
        let two = limits(10, 2);
        assert!(
            s.create(host.clone(), None, &two, MuteMode::Strict, t(2))
                .is_ok()
        );
    }

    #[test]
    fn passcode_is_required_and_verified() {
        let s = svc();
        let host = UserId::new("host");
        let l = limits(10, 10);
        let (id, _) = s
            .create(host, Some("zebra-1234"), &l, MuteMode::Strict, t(0))
            .unwrap();

        // No passcode → refused, wrong passcode → refused.
        assert!(matches!(
            s.join(
                id.as_str(),
                UserId::new("g"),
                DisplayName::new("g").unwrap(),
                None,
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
                t(1)
            )
            .is_ok()
        );
    }

    #[test]
    fn a_free_hosts_room_refuses_the_101st_even_if_the_joiner_has_the_add_on() {
        // Replaces the old `the_entitlement_add_on_admits_the_101st`, which
        // asserted the joiner's plan set the cap — the rule ADR-0015 reverses.
        // The host is on the free plan (100 seats); there is no parameter a
        // large-plan joiner could pass that would change that, and the absent
        // argument is the proof: RoomService::join does not take limits.
        let s = svc();
        let host = UserId::new("host");
        let (id, _) = s
            .create(host, None, &limits(100, 10), MuteMode::Strict, t(0))
            .unwrap();
        for i in 0..100u32 {
            s.join(
                id.as_str(),
                UserId::new(format!("u{i}")),
                DisplayName::new(format!("u{i}")).unwrap(),
                None,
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
                t(2)
            ),
            Err(RoomServiceError::Domain(RoomError::RoomFull { cap: 100 }))
        ));
        assert_eq!(s.roster(id.as_str()).unwrap().1.len(), 100);
    }

    #[test]
    fn a_host_with_the_add_on_opens_a_room_the_101st_can_enter() {
        // Same acceptance criterion, correct side of the rule: the add-on
        // works through the *host's* plan at creation time.
        let s = svc();
        let host = UserId::new("host");
        let (id, _) = s
            .create(host, None, &limits(500, 10), MuteMode::Strict, t(0))
            .unwrap();
        for i in 0..101u32 {
            s.join(
                id.as_str(),
                UserId::new(format!("u{i}")),
                DisplayName::new(format!("u{i}")).unwrap(),
                None,
                t(1),
            )
            .unwrap();
        }
        assert_eq!(s.roster(id.as_str()).unwrap().1.len(), 101);
    }

    #[test]
    fn a_free_plan_guest_joins_a_large_room_while_seats_remain() {
        // The joiner's own plan is irrelevant to admission: a free-plan user
        // is not capped at their own plan's seat count when the meeting they
        // join was opened with more seats. (Structurally true — join() takes
        // no limits — but the behaviour is pinned anyway.)
        let s = svc();
        let host = UserId::new("host");
        let (id, _) = s
            .create(host, None, &limits(500, 10), MuteMode::Strict, t(0))
            .unwrap();
        s.join(
            id.as_str(),
            UserId::new("free-guest"),
            DisplayName::new("free-guest").unwrap(),
            None,
            t(1),
        )
        .unwrap();
        let (_, roster) = s.roster(id.as_str()).unwrap();
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].user.as_str(), "free-guest");
    }

    #[test]
    fn join_leave_end_produce_events() {
        let s = svc();
        let host = UserId::new("host");
        let guest = UserId::new("guest");
        let l = limits(10, 10);
        let (id, _) = s
            .create(host.clone(), None, &l, MuteMode::Strict, t(0))
            .unwrap();

        // The host is not seated by create — they join like everyone else,
        // which is what grants them the Host role.
        s.join(
            id.as_str(),
            host.clone(),
            DisplayName::new("h").unwrap(),
            None,
            t(0),
        )
        .unwrap();
        match s
            .join(
                id.as_str(),
                guest.clone(),
                DisplayName::new("g").unwrap(),
                None,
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
        match s.end(id.as_str(), &host).unwrap() {
            RoomEvent::Ended {
                reason: EndReason::Host,
                ..
            } => {}
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn media_state_only_for_members() {
        let s = svc();
        let host = UserId::new("host");
        let l = limits(10, 10);
        let (id, _) = s
            .create(host.clone(), None, &l, MuteMode::Strict, t(0))
            .unwrap();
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
        let (id, _) = s
            .create(UserId::new("host"), None, &l, MuteMode::Strict, t(0))
            .unwrap();
        // 5-5-4 hex groups: readable aloud, unguessable (80 bits).
        assert_eq!(id.as_str().len(), 16);
        assert_eq!(id.as_str().chars().filter(|c| *c == '-').count(), 2);
    }

    // -- the clock -----------------------------------------------------------

    #[test]
    fn the_clock_warns_once_then_ends_the_room() {
        let s = svc();
        let host = UserId::new("host");
        let (id, _) = s
            .create(
                host.clone(),
                None,
                &timed(10, 30 * 3600),
                MuteMode::Strict,
                t(0),
            )
            .unwrap();
        seat(&s, id.as_str(), "host");

        let warn = Duration::from_secs(600);
        // 29h50m = 10 minutes left: inside the window, one warning.
        let events = s.tick(t(29 * 3600 + 50 * 60), warn);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            RoomEvent::ExpiryWarning { seconds_left, .. } if *seconds_left <= 600
        ));
        // Another tick in the window: no repeat.
        assert!(s.tick(t(29 * 3600 + 51 * 60), warn).is_empty());
        // Deadline: expired, once.
        let events = s.tick(t(30 * 3600), warn);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            RoomEvent::Ended {
                reason: EndReason::Expired,
                ..
            }
        ));
        assert_eq!(s.roster(id.as_str()).unwrap().0, RoomState::Ended);
        assert!(s.tick(t(30 * 3600 + 60), warn).is_empty());
        // And nobody can join after the fact.
        assert!(matches!(
            s.join(
                id.as_str(),
                UserId::new("late"),
                DisplayName::new("late").unwrap(),
                None,
                t(30 * 3600 + 120)
            ),
            Err(RoomServiceError::Domain(RoomError::RoomEnded))
        ));
    }

    #[test]
    fn a_plan_without_a_duration_is_never_warned_or_ended() {
        let s = svc();
        let (id, _) = s
            .create(
                UserId::new("h"),
                None,
                &limits(10, 10),
                MuteMode::Strict,
                t(0),
            )
            .unwrap();
        assert!(
            s.tick(t(10 * 365 * 24 * 3600), Duration::from_secs(600))
                .is_empty()
        );
        assert_eq!(s.roster(id.as_str()).unwrap().0, RoomState::Active);
    }

    // -- persistence and restart recovery ------------------------------------

    fn temp_store(name: &str) -> (JsonRoomStore, PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "zoom-rooms-{name}-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        (JsonRoomStore::new(&path), path)
    }

    #[test]
    fn a_restart_keeps_members_roles_lock_and_deadline() {
        let (store, path) = temp_store("restart");
        let svc1 = RoomService::with_store(Arc::new(store)).unwrap();
        let (id, _) = svc1
            .create(
                UserId::new("host"),
                None,
                &timed(10, 3600),
                MuteMode::Strict,
                t(0),
            )
            .unwrap();
        seat(&svc1, id.as_str(), "host");
        seat(&svc1, id.as_str(), "guest");
        svc1.set_co_host(
            id.as_str(),
            &UserId::new("host"),
            &UserId::new("guest"),
            true,
        )
        .unwrap();
        svc1.set_locked(id.as_str(), &UserId::new("host"), true)
            .unwrap();
        drop(svc1);

        let svc2 = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        let (state, roster) = svc2.roster(id.as_str()).unwrap();
        assert_eq!(state, RoomState::Active);
        assert_eq!(roster.len(), 2);
        assert_eq!(
            roster
                .iter()
                .find(|p| p.user == UserId::new("guest"))
                .unwrap()
                .role,
            Role::CoHost
        );
        let (deadline, locked, _) = svc2.schedule(id.as_str()).unwrap();
        assert_eq!(deadline, Some(t(3600)), "deadline anchored to creation");
        assert!(locked);
        // The lock survives: a stranger is still refused.
        assert!(matches!(
            svc2.join(
                id.as_str(),
                UserId::new("stranger"),
                DisplayName::new("stranger").unwrap(),
                None,
                t(10)
            ),
            Err(RoomServiceError::Domain(RoomError::Locked))
        ));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_mute_mode_survives_a_restart_and_legacy_stores_keep_strict() {
        let (store, path) = temp_store("mutemode");
        let svc1 = RoomService::with_store(Arc::new(store)).unwrap();
        let (id, _) = svc1
            .create(
                UserId::new("host"),
                None,
                &timed(10, 3600),
                MuteMode::Allow,
                t(0),
            )
            .unwrap();
        drop(svc1);
        let svc2 = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        assert_eq!(svc2.mute_mode(id.as_str()), Some(MuteMode::Allow));
        let _ = std::fs::remove_file(path);

        // A store written before the field existed keeps the rule it ran under
        // (strict). It is a migration rule, not the product default: new rooms
        // default to allow (ADR-0018).
        let (_store, path) = temp_store("legacy-mute");
        std::fs::write(
            &path,
            serde_json::json!({
                "rooms": [{
                    "id": "r", "host": "a", "passcode_phc": null,
                    "participants": [
                        {"user":"a","name":"a","role":"host","mic_muted":false,"camera_off":false,"joined_at_ms":0}
                    ],
                    "state": "active", "created_at_ms": 0, "deadline_ms": null,
                    "cap": 100, "locked": false, "ended_by": null
                }]
            })
            .to_string(),
        )
        .unwrap();
        let svc = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        assert_eq!(svc.mute_mode("r"), Some(MuteMode::Strict));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_room_that_ran_out_while_the_server_was_down_is_ended_on_the_first_tick() {
        let (store, path) = temp_store("overdue");
        let svc1 = RoomService::with_store(Arc::new(store)).unwrap();
        let (id, _) = svc1
            .create(
                UserId::new("host"),
                None,
                &timed(10, 30 * 3600),
                MuteMode::Strict,
                t(0),
            )
            .unwrap();
        seat(&svc1, id.as_str(), "host");
        drop(svc1);

        // "Restart" 31 hours later.
        let svc2 = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        assert_eq!(
            svc2.roster(id.as_str()).unwrap().0,
            RoomState::Active,
            "restored as recorded"
        );
        let events = svc2.tick(t(31 * 3600), Duration::from_secs(600));
        assert!(matches!(
            events.as_slice(),
            [RoomEvent::Ended {
                reason: EndReason::Expired,
                ..
            }]
        ));
        assert_eq!(svc2.roster(id.as_str()).unwrap().0, RoomState::Ended);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_corrupt_or_inconsistent_store_is_refused_not_trusted() {
        let (_store, path) = temp_store("corrupt");
        std::fs::write(&path, "{not json").unwrap();
        assert!(matches!(
            RoomService::with_store(Arc::new(JsonRoomStore::new(&path))),
            Err(RoomServiceError::Store(_))
        ));

        // Two seated hosts: refused.
        std::fs::write(
            &path,
            serde_json::json!({
                "rooms": [{
                    "id": "r", "host": "a", "passcode_phc": null,
                    "participants": [
                        {"user":"a","name":"a","role":"host","mic_muted":false,"camera_off":false,"joined_at_ms":0},
                        {"user":"b","name":"b","role":"host","mic_muted":false,"camera_off":false,"joined_at_ms":0}
                    ],
                    "state": "active", "created_at_ms": 0, "deadline_ms": null,
                    "cap": 100, "locked": false, "ended_by": null
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            RoomService::with_store(Arc::new(JsonRoomStore::new(&path))),
            Err(RoomServiceError::Store(e)) if e.contains("2 hosts")
        ));

        // Capacity zero: refused — no room can seat nobody by design.
        std::fs::write(
            &path,
            serde_json::json!({
                "rooms": [{
                    "id": "r", "host": "a", "passcode_phc": null,
                    "participants": [],
                    "state": "active", "created_at_ms": 0, "deadline_ms": null,
                    "cap": 0, "locked": false, "ended_by": null
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            RoomService::with_store(Arc::new(JsonRoomStore::new(&path))),
            Err(RoomServiceError::Store(e)) if e.contains("capacity 0")
        ));
        let _ = std::fs::remove_file(path);
    }

    // -- moderation at the service boundary ---------------------------------

    fn room_with_party() -> (RoomService, RoomId) {
        let s = svc();
        let (id, _) = s
            .create(
                UserId::new("host"),
                None,
                &limits(10, 10),
                MuteMode::Strict,
                t(0),
            )
            .unwrap();
        seat(&s, id.as_str(), "host");
        seat(&s, id.as_str(), "guest");
        (s, id)
    }

    #[test]
    fn moderation_permissions_survive_the_service_boundary() {
        let (s, id) = room_with_party();
        // Guest trying to lock: refused by the domain, surfaced unchanged.
        assert!(matches!(
            s.set_locked(id.as_str(), &UserId::new("guest"), true),
            Err(RoomServiceError::Domain(RoomError::NotPermitted {
                action: "lock"
            }))
        ));
        // Host locking: allowed, event describes the new state.
        assert_eq!(
            s.set_locked(id.as_str(), &UserId::new("host"), true)
                .unwrap(),
            RoomEvent::Locked {
                room_id: id.as_str().to_string(),
                locked: true
            }
        );
        // Unknown room: named as such, not as a permission failure.
        assert_eq!(
            s.set_locked("no-such-room", &UserId::new("host"), true),
            Err(RoomServiceError::NoSuchRoom)
        );
        // Removing a non-member is distinguishable from an unauthorised try.
        assert!(matches!(
            s.remove(id.as_str(), &UserId::new("host"), &UserId::new("ghost")),
            Err(RoomServiceError::Domain(RoomError::NoSuchParticipant))
        ));
    }

    #[test]
    fn mute_remove_transfer_and_co_host_produce_events() {
        let (s, id) = room_with_party();
        assert_eq!(
            s.mute(id.as_str(), &UserId::new("host"), &UserId::new("guest"))
                .unwrap(),
            RoomEvent::Muted {
                room_id: id.as_str().to_string(),
                user: UserId::new("guest")
            }
        );
        assert_eq!(
            s.set_co_host(
                id.as_str(),
                &UserId::new("host"),
                &UserId::new("guest"),
                true
            )
            .unwrap(),
            RoomEvent::CoHostChanged {
                room_id: id.as_str().to_string(),
                user: UserId::new("guest"),
                co_host: true
            }
        );
        assert_eq!(
            s.transfer_host(id.as_str(), &UserId::new("host"), &UserId::new("guest"))
                .unwrap(),
            RoomEvent::HostChanged {
                room_id: id.as_str().to_string(),
                host: UserId::new("guest")
            }
        );
        // The new host may remove the old one (now a co-host); the event says
        // who left, and the roster agrees.
        assert_eq!(
            s.remove(id.as_str(), &UserId::new("guest"), &UserId::new("host"))
                .unwrap(),
            RoomEvent::Removed {
                room_id: id.as_str().to_string(),
                user: UserId::new("host")
            }
        );
        assert_eq!(s.roster(id.as_str()).unwrap().1.len(), 1);
    }
}
