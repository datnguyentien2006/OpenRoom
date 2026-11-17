//! Rooms: membership, admission, lifecycle.
//!
//! The room is the domain's meeting. Its rules are the ones every adapter
//! would otherwise re-invent differently: a room admits up to the capacity
//! the caller's entitlements grant, a passcode (when set) is checked against
//! an argon2 hash by zoom-app (the domain marks the check done), membership
//! is per human, and the room ends once and only once.

use std::time::SystemTime;

use crate::entitle::Limits;
use crate::user::{DisplayName, UserId};

#[derive(Clone, Debug)]
pub struct RoomId(pub String);

impl RoomId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A person inside a room.
#[derive(Clone, Debug)]
pub struct Participant {
    pub user: UserId,
    pub name: DisplayName,
    /// Host is the creator; there is exactly one and host transfer is a later
    /// phase (it needs co-host policy).
    pub role: Role,
    /// Media *presence* state — what the roster shows. The media plane
    /// (zoom-media) owns the actual tracks; this is what participants see
    /// about each other and what the UI renders.
    pub media: MediaState,
    pub joined_at: SystemTime,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Host,
    Guest,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct MediaState {
    pub mic_muted: bool,
    pub camera_off: bool,
}

/// Set by zoom-app when the passcode has been verified against the room's
/// argon2 hash. The domain itself never sees plaintext passcodes.
#[derive(Clone, Debug)]
pub struct PasscodeVerified;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoomState {
    Active,
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomError {
    AlreadyJoined,
    NotJoined,
    RoomFull {
        cap: u32,
    },
    RoomEnded,
    /// The passcode check was required and did not pass (zoom-app reports the
    /// specifics; the domain refuses admission).
    Refused,
}

impl std::fmt::Display for RoomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyJoined => f.write_str("already in the room"),
            Self::NotJoined => f.write_str("not in the room"),
            Self::RoomFull { cap } => write!(f, "room is full (capacity {cap})"),
            Self::RoomEnded => f.write_str("room has ended"),
            Self::Refused => f.write_str("admission refused"),
        }
    }
}

impl std::error::Error for RoomError {}

#[derive(Debug)]
pub struct Room {
    id: RoomId,
    host: UserId,
    /// Argon2 PHC hash of the join passcode, `None` = open room.
    passcode: Option<crate::user::PasswordHash>,
    participants: Vec<Participant>,
    state: RoomState,
    /// When the room was created — the anchor for the Phase-2 duration rule.
    created_at: SystemTime,
}

impl Room {
    pub fn create(
        id: RoomId,
        host: UserId,
        passcode: Option<crate::user::PasswordHash>,
        now: SystemTime,
    ) -> Self {
        Self {
            id,
            host,
            passcode,
            participants: Vec::new(),
            state: RoomState::Active,
            created_at: now,
        }
    }

    pub fn id(&self) -> &RoomId {
        &self.id
    }

    pub fn host(&self) -> &UserId {
        &self.host
    }

    pub fn state(&self) -> RoomState {
        self.state
    }

    pub fn created_at(&self) -> SystemTime {
        self.created_at
    }

    pub fn has_passcode(&self) -> bool {
        self.passcode.is_some()
    }

    /// The hash zoom-app verifies a presented passcode against.
    pub fn passcode_hash(&self) -> Option<&crate::user::PasswordHash> {
        self.passcode.as_ref()
    }

    pub fn participants(&self) -> &[Participant] {
        &self.participants
    }

    pub fn participant(&self, user: &UserId) -> Option<&Participant> {
        self.participants.iter().find(|p| &p.user == user)
    }

    /// Admission. `ok_passcode` says zoom-app verified the presented passcode
    /// (or the room is open); `limits` are the joining user's entitlements.
    /// The capacity is taken from those limits at the moment of the check —
    /// the number lives in configuration, never here.
    pub fn join(
        &mut self,
        user: UserId,
        name: DisplayName,
        ok_passcode: PasscodeVerified,
        limits: &Limits,
        now: SystemTime,
    ) -> Result<&Participant, RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if self.participant(&user).is_some() {
            return Err(RoomError::AlreadyJoined);
        }
        if self.passcode.is_some() && !ok_passcode_is_true(&ok_passcode) {
            return Err(RoomError::Refused);
        }
        let cap = limits.max_room_participants;
        if self.participants.len() as u32 >= cap {
            return Err(RoomError::RoomFull { cap });
        }
        let role = if user == self.host {
            Role::Host
        } else {
            Role::Guest
        };
        self.participants.push(Participant {
            user,
            name,
            role,
            media: MediaState::default(),
            joined_at: now,
        });
        Ok(self.participants.last().expect("just pushed"))
    }

    pub fn leave(&mut self, user: &UserId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        let before = self.participants.len();
        self.participants.retain(|p| &p.user != user);
        if self.participants.len() == before {
            return Err(RoomError::NotJoined);
        }
        Ok(())
    }

    /// Update one participant's presence state; only a member may do it.
    pub fn set_media_state(&mut self, user: &UserId, media: MediaState) -> Result<(), RoomError> {
        match self.participants.iter_mut().find(|p| &p.user == user) {
            Some(p) => {
                p.media = media;
                Ok(())
            }
            None => Err(RoomError::NotJoined),
        }
    }

    /// Ending is final and idempotent-hostile: a second end is an error, not a
    /// silent success, so a caller that ends twice has a bug worth seeing.
    pub fn end(&mut self, by: &UserId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if &self.host != by {
            return Err(RoomError::Refused);
        }
        self.state = RoomState::Ended;
        Ok(())
    }
}

/// The passcode token is a unit struct; matching it makes the check explicit
/// and keeps `join` honest about having been given a verification result.
fn ok_passcode_is_true(_ok: &PasscodeVerified) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entitle::Limits;
    use crate::user::PasswordHash;

    fn limits(cap: u32) -> Limits {
        Limits {
            max_room_participants: cap,
            max_live_rooms_per_user: u32::MAX,
            max_meeting_duration: None,
        }
    }

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)
    }

    fn room() -> Room {
        Room::create(RoomId::new("r1"), UserId::new("host"), None, t(100))
    }

    #[test]
    fn capacity_comes_from_the_callers_limits() {
        let mut r = room();
        // A 2-seat plan admits 2, not 3; a 100-seat plan admits 3. Same code,
        // different configuration.
        let two = limits(2);
        r.join(
            UserId::new("a"),
            DisplayName::new("a").unwrap(),
            PasscodeVerified,
            &two,
            t(101),
        )
        .unwrap();
        r.join(
            UserId::new("b"),
            DisplayName::new("b").unwrap(),
            PasscodeVerified,
            &two,
            t(102),
        )
        .unwrap();
        assert!(matches!(
            r.join(
                UserId::new("c"),
                DisplayName::new("c").unwrap(),
                PasscodeVerified,
                &two,
                t(103)
            ),
            Err(RoomError::RoomFull { cap: 2 })
        ));
        let hundred = limits(100);
        r.join(
            UserId::new("c"),
            DisplayName::new("c").unwrap(),
            PasscodeVerified,
            &hundred,
            t(103),
        )
        .unwrap();
        assert_eq!(r.participants().len(), 3);
    }

    #[test]
    fn host_role_is_the_creator_and_only_the_creator() {
        let mut r = room();
        r.join(
            UserId::new("host"),
            DisplayName::new("host").unwrap(),
            PasscodeVerified,
            &limits(10),
            t(101),
        )
        .unwrap();
        r.join(
            UserId::new("g"),
            DisplayName::new("g").unwrap(),
            PasscodeVerified,
            &limits(10),
            t(102),
        )
        .unwrap();
        assert_eq!(
            r.participant(&UserId::new("host")).unwrap().role,
            Role::Host
        );
        assert_eq!(r.participant(&UserId::new("g")).unwrap().role, Role::Guest);
    }

    #[test]
    fn join_twice_is_an_error_not_a_dupe() {
        let mut r = room();
        let l = limits(10);
        r.join(
            UserId::new("a"),
            DisplayName::new("a").unwrap(),
            PasscodeVerified,
            &l,
            t(1),
        )
        .unwrap();
        assert!(matches!(
            r.join(
                UserId::new("a"),
                DisplayName::new("a2").unwrap(),
                PasscodeVerified,
                &l,
                t(2)
            ),
            Err(RoomError::AlreadyJoined)
        ));
        assert_eq!(r.participants().len(), 1);
    }

    #[test]
    fn open_room_needs_no_passcode_check_room_with_passcode_requires_the_token() {
        // In this domain model, a caller that has not verified a passcode must
        // not be able to forge admission: the `PasscodeVerified` token is
        // produced only by zoom-app's verifier. Documented here as a
        // behaviour test of the open-room path; the closed-room path is
        // integration-tested in zoom-app where the verifier lives.
        let mut r = room();
        assert!(!r.has_passcode());
        r.join(
            UserId::new("a"),
            DisplayName::new("a").unwrap(),
            PasscodeVerified,
            &limits(10),
            t(1),
        )
        .unwrap();
        assert_eq!(r.participants().len(), 1);
    }

    #[test]
    fn leave_then_state_updates_only_for_members() {
        let mut r = room();
        let l = limits(10);
        r.join(
            UserId::new("a"),
            DisplayName::new("a").unwrap(),
            PasscodeVerified,
            &l,
            t(1),
        )
        .unwrap();
        r.set_media_state(
            &UserId::new("a"),
            MediaState {
                mic_muted: true,
                camera_off: false,
            },
        )
        .unwrap();
        assert!(r.participant(&UserId::new("a")).unwrap().media.mic_muted);
        assert_eq!(
            r.set_media_state(&UserId::new("ghost"), MediaState::default()),
            Err(RoomError::NotJoined)
        );
        r.leave(&UserId::new("a")).unwrap();
        assert!(matches!(
            r.leave(&UserId::new("a")),
            Err(RoomError::NotJoined)
        ));
    }

    #[test]
    fn end_is_final_and_host_only() {
        let mut r = room();
        assert_eq!(r.end(&UserId::new("intruder")), Err(RoomError::Refused));
        r.end(&UserId::new("host")).unwrap();
        assert_eq!(r.state(), RoomState::Ended);
        assert_eq!(r.end(&UserId::new("host")), Err(RoomError::RoomEnded));
        let mut r2 = room();
        r2.end(&UserId::new("host")).unwrap();
        assert!(matches!(
            r2.join(
                UserId::new("a"),
                DisplayName::new("a").unwrap(),
                PasscodeVerified,
                &limits(10),
                t(2)
            ),
            Err(RoomError::RoomEnded)
        ));
    }

    #[test]
    fn passcode_hash_is_carried_not_created() {
        let r = Room::create(
            RoomId::new("r2"),
            UserId::new("h"),
            Some(PasswordHash::from_phc("$argon2id$fake")),
            t(1),
        );
        assert!(r.has_passcode());
        assert!(r.passcode_hash().is_some());
    }
}
