//! The in-memory repository and its lookups.

use std::collections::{BTreeMap, HashMap};

use zoom_core::call::Call;
use zoom_core::chat::ChatMessage;
use zoom_core::clip::Clip;
use zoom_core::error::{CoreError, CoreResult};
use zoom_core::id::{CallId, ClipId, MeetingNumber, NoteId, UserId};
use zoom_core::meeting::Meeting;
use zoom_core::note::Note;
use zoom_core::participant::Participant;
use zoom_core::user::User;

/// Borrowed view of every map the store owns, in `from_parts` order. Only
/// persistence uses it.
pub(crate) type Parts<'a> = (
    &'a BTreeMap<UserId, User>,
    &'a BTreeMap<MeetingNumber, Meeting>,
    &'a BTreeMap<MeetingNumber, Vec<Participant>>,
    &'a BTreeMap<MeetingNumber, Vec<ChatMessage>>,
    &'a BTreeMap<CallId, Call>,
    &'a BTreeMap<NoteId, Note>,
    &'a BTreeMap<ClipId, Clip>,
);

/// Every entity the server persists, keyed by its id.
///
/// `BTreeMap` is used throughout so listings come out in a stable order, which
/// keeps test expectations and any exported file deterministic.
#[derive(Debug, Default, Clone)]
pub struct Store {
    users: BTreeMap<UserId, User>,
    email_index: HashMap<String, UserId>,
    meetings: BTreeMap<MeetingNumber, Meeting>,
    rosters: BTreeMap<MeetingNumber, Vec<Participant>>,
    chat: BTreeMap<MeetingNumber, Vec<ChatMessage>>,
    calls: BTreeMap<CallId, Call>,
    notes: BTreeMap<NoteId, Note>,
    clips: BTreeMap<ClipId, Clip>,
}

impl Store {
    pub fn new() -> Store {
        Store::default()
    }

    /// True when nothing has been stored yet.
    pub fn is_empty(&self) -> bool {
        self.users.is_empty() && self.meetings.is_empty() && self.notes.is_empty()
    }

    // -- users ----------------------------------------------------------

    /// Add a user. The id and the email must both be unused.
    pub fn insert_user(&mut self, user: User) -> CoreResult<()> {
        if self.email_index.contains_key(&user.email) {
            return Err(CoreError::conflict("that email address is already registered"));
        }
        if self.users.contains_key(&user.id) {
            return Err(CoreError::conflict("that user id is already taken"));
        }
        self.email_index.insert(user.email.clone(), user.id.clone());
        self.users.insert(user.id.clone(), user);
        Ok(())
    }

    /// Replace a stored user. Handles an email change by re-pointing the index.
    pub fn update_user(&mut self, user: User) -> CoreResult<()> {
        let previous = self
            .users
            .get(&user.id)
            .ok_or_else(|| CoreError::not_found("no such user"))?;
        let old_email = previous.email.clone();
        if old_email != user.email {
            if self.email_index.contains_key(&user.email) {
                return Err(CoreError::conflict("that email address is already registered"));
            }
            self.email_index.remove(&old_email);
            self.email_index.insert(user.email.clone(), user.id.clone());
        }
        self.users.insert(user.id.clone(), user);
        Ok(())
    }

    pub fn user(&self, id: &UserId) -> Option<&User> {
        self.users.get(id)
    }

    pub fn user_mut(&mut self, id: &UserId) -> Option<&mut User> {
        self.users.get_mut(id)
    }

    pub fn user_by_email(&self, email: &str) -> Option<&User> {
        let normalised = email.trim().to_ascii_lowercase();
        self.email_index
            .get(&normalised)
            .and_then(|id| self.users.get(id))
    }

    pub fn users(&self) -> impl Iterator<Item = &User> {
        self.users.values()
    }

    pub fn user_count(&self) -> usize {
        self.users.len()
    }

    // -- meetings -------------------------------------------------------

    pub fn insert_meeting(&mut self, meeting: Meeting) -> CoreResult<()> {
        if self.meetings.contains_key(&meeting.number) {
            return Err(CoreError::conflict("that meeting number is already in use"));
        }
        self.rosters.entry(meeting.number).or_default();
        self.chat.entry(meeting.number).or_default();
        self.meetings.insert(meeting.number, meeting);
        Ok(())
    }

    pub fn meeting(&self, number: MeetingNumber) -> Option<&Meeting> {
        self.meetings.get(&number)
    }

    pub fn meeting_mut(&mut self, number: MeetingNumber) -> Option<&mut Meeting> {
        self.meetings.get_mut(&number)
    }

    pub fn meetings(&self) -> impl Iterator<Item = &Meeting> {
        self.meetings.values()
    }

    /// Meetings hosted by one user, in number order.
    pub fn meetings_hosted_by(&self, host: &UserId) -> Vec<&Meeting> {
        self.meetings
            .values()
            .filter(|m| &m.host == host)
            .collect()
    }

    /// Whether a meeting number is already allocated.
    pub fn meeting_number_taken(&self, number: MeetingNumber) -> bool {
        self.meetings.contains_key(&number)
    }

    // -- rosters --------------------------------------------------------

    pub fn roster(&self, number: MeetingNumber) -> &[Participant] {
        self.rosters.get(&number).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn roster_mut(&mut self, number: MeetingNumber) -> Option<&mut Vec<Participant>> {
        self.rosters.get_mut(&number)
    }

    pub fn push_participant(
        &mut self,
        number: MeetingNumber,
        participant: Participant,
    ) -> CoreResult<()> {
        let roster = self
            .rosters
            .get_mut(&number)
            .ok_or_else(|| CoreError::not_found("no such meeting"))?;
        roster.push(participant);
        Ok(())
    }

    // -- chat -----------------------------------------------------------

    pub fn push_message(&mut self, message: ChatMessage) -> CoreResult<()> {
        let log = self
            .chat
            .get_mut(&message.meeting)
            .ok_or_else(|| CoreError::not_found("no such meeting"))?;
        log.push(message);
        Ok(())
    }

    pub fn messages(&self, number: MeetingNumber) -> &[ChatMessage] {
        self.chat.get(&number).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn message_mut(
        &mut self,
        number: MeetingNumber,
        id: &zoom_core::MessageId,
    ) -> Option<&mut ChatMessage> {
        self.chat
            .get_mut(&number)
            .and_then(|log| log.iter_mut().find(|m| &m.id == id))
    }

    // -- calls ----------------------------------------------------------

    pub fn insert_call(&mut self, call: Call) -> CoreResult<()> {
        if self.calls.contains_key(&call.id) {
            return Err(CoreError::conflict("that call id is already in use"));
        }
        self.calls.insert(call.id.clone(), call);
        Ok(())
    }

    pub fn call(&self, id: &CallId) -> Option<&Call> {
        self.calls.get(id)
    }

    pub fn call_mut(&mut self, id: &CallId) -> Option<&mut Call> {
        self.calls.get_mut(id)
    }

    pub fn calls_for(&self, user: &UserId) -> Vec<&Call> {
        self.calls.values().filter(|c| &c.user == user).collect()
    }

    // -- notes ----------------------------------------------------------

    pub fn insert_note(&mut self, note: Note) -> CoreResult<()> {
        if self.notes.contains_key(&note.id) {
            return Err(CoreError::conflict("that note id is already in use"));
        }
        self.notes.insert(note.id.clone(), note);
        Ok(())
    }

    pub fn note(&self, id: &NoteId) -> Option<&Note> {
        self.notes.get(id)
    }

    pub fn note_mut(&mut self, id: &NoteId) -> Option<&mut Note> {
        self.notes.get_mut(id)
    }

    pub fn remove_note(&mut self, id: &NoteId) -> CoreResult<Note> {
        self.notes
            .remove(id)
            .ok_or_else(|| CoreError::not_found("no such note"))
    }

    pub fn notes_for(&self, owner: &UserId) -> Vec<&Note> {
        self.notes.values().filter(|n| &n.owner == owner).collect()
    }

    // -- clips ----------------------------------------------------------

    pub fn insert_clip(&mut self, clip: Clip) -> CoreResult<()> {
        if self.clips.contains_key(&clip.id) {
            return Err(CoreError::conflict("that clip id is already in use"));
        }
        self.clips.insert(clip.id.clone(), clip);
        Ok(())
    }

    pub fn clip(&self, id: &ClipId) -> Option<&Clip> {
        self.clips.get(id)
    }

    pub fn clip_mut(&mut self, id: &ClipId) -> Option<&mut Clip> {
        self.clips.get_mut(id)
    }

    pub fn clips_for(&self, owner: &UserId) -> Vec<&Clip> {
        self.clips.values().filter(|c| &c.owner == owner).collect()
    }

    // -- used by persistence --------------------------------------------

    pub(crate) fn parts(&self) -> Parts<'_> {
        (
            &self.users,
            &self.meetings,
            &self.rosters,
            &self.chat,
            &self.calls,
            &self.notes,
            &self.clips,
        )
    }

    pub(crate) fn from_parts(
        users: BTreeMap<UserId, User>,
        meetings: BTreeMap<MeetingNumber, Meeting>,
        rosters: BTreeMap<MeetingNumber, Vec<Participant>>,
        chat: BTreeMap<MeetingNumber, Vec<ChatMessage>>,
        calls: BTreeMap<CallId, Call>,
        notes: BTreeMap<NoteId, Note>,
        clips: BTreeMap<ClipId, Clip>,
    ) -> CoreResult<Store> {
        let mut email_index = HashMap::new();
        for user in users.values() {
            if let Some(existing) = email_index.insert(user.email.clone(), user.id.clone()) {
                return Err(CoreError::invalid(format!(
                    "two users share the email address `{}`: {existing}",
                    user.email
                )));
            }
        }
        Ok(Store {
            users,
            email_index,
            meetings,
            rosters,
            chat,
            calls,
            notes,
            clips,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zoom_core::id::{MeetingNumber, UserId};
    use zoom_core::meeting::{MeetingOptions, ScheduleKind};
    use zoom_core::user::Role;

    fn user(id: &str, email: &str) -> User {
        User::new(
            UserId::parse(id).unwrap(),
            email,
            "Person",
            "hash".into(),
            MeetingNumber::new(123_456_789).unwrap(),
            Role::Member,
            0,
        )
        .unwrap()
    }

    fn meeting(number: u64, host: UserId) -> Meeting {
        Meeting::new(
            MeetingNumber::new(number).unwrap(),
            host,
            "Topic",
            Some("abcd"),
            ScheduleKind::Instant,
            MeetingOptions::default(),
            0,
            30,
            0,
        )
        .unwrap()
    }

    #[test]
    fn duplicate_users_are_refused() {
        let mut s = Store::new();
        s.insert_user(user("u1", "a@b.com")).unwrap();
        // Same email, different id.
        assert!(s.insert_user(user("u2", "a@b.com")).is_err());
        // Same id, different email.
        assert!(s.insert_user(user("u1", "c@d.com")).is_err());
        assert_eq!(s.user_count(), 1);
    }

    #[test]
    fn email_lookup_is_case_insensitive() {
        let mut s = Store::new();
        s.insert_user(user("u1", "Ann@Example.com")).unwrap();
        assert!(s.user_by_email("ann@example.com").is_some());
        assert!(s.user_by_email("ANN@EXAMPLE.COM ").is_some());
    }

    #[test]
    fn changing_an_email_repoints_the_index() {
        let mut s = Store::new();
        s.insert_user(user("u1", "a@b.com")).unwrap();
        let mut u = s.user(&UserId::parse("u1").unwrap()).unwrap().clone();
        u.email = "new@b.com".into();
        s.update_user(u).unwrap();
        assert!(s.user_by_email("a@b.com").is_none());
        assert!(s.user_by_email("new@b.com").is_some());
    }

    #[test]
    fn meeting_numbers_are_unique() {
        let mut s = Store::new();
        let host = UserId::parse("h").unwrap();
        s.insert_meeting(meeting(123_456_789, host.clone())).unwrap();
        assert!(s.meeting_number_taken(MeetingNumber::new(123_456_789).unwrap()));
        assert!(s.insert_meeting(meeting(123_456_789, host)).is_err());
    }

    #[test]
    fn hosted_meetings_are_filtered() {
        let mut s = Store::new();
        let h1 = UserId::parse("h1").unwrap();
        let h2 = UserId::parse("h2").unwrap();
        s.insert_meeting(meeting(123_456_789, h1.clone())).unwrap();
        s.insert_meeting(meeting(223_456_789, h1.clone())).unwrap();
        s.insert_meeting(meeting(323_456_789, h2)).unwrap();
        assert_eq!(s.meetings_hosted_by(&h1).len(), 2);
    }
}
