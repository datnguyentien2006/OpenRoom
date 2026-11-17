//! End-to-end tests: a real `Client` talking to a real `Server` over an
//! in-process transport. Every call goes through the wire protocol, the
//! dispatcher, the store and the event push, so these cover the full stack
//! rather than one layer in isolation.

use std::time::Duration;

use zoom_client::{by_user, ChatTarget, Client, Event};
use zoom_core::meeting::MeetingOptions;
use zoom_core::participant::ParticipationState;
use zoom_server::Server;

/// A server plus one connected client.
fn connect(server: &Server) -> Client {
    Client::connect(Box::new(server.connect_local()))
}

/// Default options with the passcode and waiting room disabled, which is what
/// most of these tests want.
fn open_options() -> MeetingOptions {
    MeetingOptions {
        waiting_room: false,
        require_passcode: false,
        ..MeetingOptions::default()
    }
}

/// Wait for the next event matching `want`, failing the test if none arrives.
fn expect_event<F>(client: &mut Client, want: F) -> Event
where
    F: Fn(&Event) -> bool,
{
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(!left.is_zero(), "timed out waiting for the expected event");
        if let Some(event) = client.poll_event(left) {
            if want(&event) {
                return event;
            }
        }
    }
}

#[test]
fn a_host_registers_and_starts_an_instant_meeting() {
    let server = Server::new();
    let mut host = connect(&server);

    let user = host
        .register("host@example.com", "Host", "correct horse")
        .expect("registration succeeds");
    assert_eq!(user.display_name, "Host");
    // A personal meeting number is allocated at registration.
    assert!(user.personal_meeting_number.value() > 0);

    let (meeting, participant) = host
        .start_instant_meeting("Weekly sync", None, open_options())
        .expect("the meeting starts");
    assert!(meeting.is_active());
    assert_eq!(participant.display_name, "Host");
    assert!(participant.role.is_privileged());

    let listed = host.list_meetings().expect("meetings list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].number, meeting.number);
}

#[test]
fn a_guest_waits_in_the_waiting_room_until_the_host_admits_them() {
    let server = Server::new();
    let mut host = connect(&server);
    let mut guest = connect(&server);

    host.register("host@example.com", "Host", "correct horse")
        .expect("host registers");
    let guest_user = guest
        .register("guest@example.com", "Guest", "battery staple")
        .expect("guest registers");

    let options = MeetingOptions {
        waiting_room: true,
        require_passcode: false,
        ..MeetingOptions::default()
    };
    let (meeting, _) = host
        .start_instant_meeting("Standup", None, options)
        .expect("the meeting starts");

    let (participant, waiting) = guest
        .join_meeting(meeting.number, None, None)
        .expect("the guest joins");
    assert!(waiting, "the guest should land in the waiting room");
    assert_eq!(participant.state, ParticipationState::Waiting);

    // The host is told someone is waiting.
    let event = expect_event(&mut host, |e| {
        matches!(e, Event::ParticipantWaiting { .. })
    });
    match event {
        Event::ParticipantWaiting { number, peer } => {
            assert_eq!(number, meeting.number);
            assert_eq!(peer, by_user(guest_user.id.clone()));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Admitting them moves them into the meeting for both sides.
    let admitted = host
        .admit(meeting.number, by_user(guest_user.id.clone()))
        .expect("the host admits the guest");
    assert_eq!(admitted.state, ParticipationState::Joined);

    let event = expect_event(&mut guest, |e| {
        matches!(e, Event::ParticipantJoined { .. })
    });
    match event {
        Event::ParticipantJoined { participant, .. } => {
            assert_eq!(participant.display_name, "Guest");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let roster = host
        .list_participants(meeting.number)
        .expect("the roster lists");
    assert_eq!(roster.len(), 2);
    assert!(roster.iter().all(|p| p.state == ParticipationState::Joined));
}

#[test]
fn in_meeting_chat_reaches_the_other_participant_as_an_event() {
    let server = Server::new();
    let mut host = connect(&server);
    let mut guest = connect(&server);

    host.register("host@example.com", "Host", "correct horse")
        .expect("host registers");
    guest
        .register("guest@example.com", "Guest", "battery staple")
        .expect("guest registers");

    let (meeting, _) = host
        .start_instant_meeting("Chat", None, open_options())
        .expect("the meeting starts");
    guest
        .join_meeting(meeting.number, None, None)
        .expect("the guest joins");

    guest
        .send_chat(meeting.number, ChatTarget::Everyone, "hello all")
        .expect("the message sends");

    let event = expect_event(&mut host, |e| matches!(e, Event::ChatReceived { .. }));
    match event {
        Event::ChatReceived { message } => {
            assert_eq!(message.body, "hello all");
            assert_eq!(message.sender_name, "Guest");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // The history is visible to both, and holds exactly one message.
    let history = host.list_chat(meeting.number).expect("the history lists");
    assert_eq!(history.len(), 1);
}

#[test]
fn a_chat_message_marked_direct_is_only_visible_to_its_recipient() {
    let server = Server::new();
    let mut host = connect(&server);
    let mut guest = connect(&server);

    host.register("host@example.com", "Host", "correct horse")
        .expect("host registers");
    let guest_user = guest
        .register("guest@example.com", "Guest", "battery staple")
        .expect("guest registers");

    let (meeting, _) = host
        .start_instant_meeting("Whisper", None, open_options())
        .expect("the meeting starts");
    guest
        .join_meeting(meeting.number, None, None)
        .expect("the guest joins");

    let host_user = host.whoami().expect("the host is signed in");
    guest
        .send_chat(
            meeting.number,
            ChatTarget::Direct(host_user.id.clone()),
            "just for you",
        )
        .expect("the direct message sends");

    let host_history = host.list_chat(meeting.number).expect("host history");
    assert_eq!(host_history.len(), 1);
    assert_eq!(host_history[0].body, "just for you");

    // The sender sees their own message; nobody else is addressed.
    let guest_history = guest.list_chat(meeting.number).expect("guest history");
    assert_eq!(guest_history.len(), 1);

    let _ = guest_user;
}

#[test]
fn a_passcode_is_required_when_the_meeting_declares_one() {
    let server = Server::new();
    let mut host = connect(&server);
    let mut guest = connect(&server);

    host.register("host@example.com", "Host", "correct horse")
        .expect("host registers");
    guest
        .register("guest@example.com", "Guest", "battery staple")
        .expect("guest registers");

    let options = MeetingOptions {
        waiting_room: false,
        require_passcode: true,
        ..MeetingOptions::default()
    };
    let (meeting, _) = host
        .start_instant_meeting("Locked", Some("s3cret"), options)
        .expect("the meeting starts");

    let err = guest
        .join_meeting(meeting.number, Some("wrong"), None)
        .expect_err("the wrong passcode is refused");
    assert_eq!(err.code(), "forbidden");

    let err = guest
        .join_meeting(meeting.number, None, None)
        .expect_err("a missing passcode is refused");
    assert_eq!(err.code(), "forbidden");

    guest
        .join_meeting(meeting.number, Some("s3cret"), None)
        .expect("the right passcode is accepted");
}

#[test]
fn only_the_host_may_end_a_meeting_and_everyone_is_told() {
    let server = Server::new();
    let mut host = connect(&server);
    let mut guest = connect(&server);

    host.register("host@example.com", "Host", "correct horse")
        .expect("host registers");
    guest
        .register("guest@example.com", "Guest", "battery staple")
        .expect("guest registers");

    let (meeting, _) = host
        .start_instant_meeting("Wrap up", None, open_options())
        .expect("the meeting starts");
    guest
        .join_meeting(meeting.number, None, None)
        .expect("the guest joins");

    let err = guest
        .end_meeting(meeting.number)
        .expect_err("a participant may not end the meeting");
    assert_eq!(err.code(), "forbidden");

    host.end_meeting(meeting.number).expect("the host ends it");
    let event = expect_event(&mut guest, |e| matches!(e, Event::MeetingEnded { .. }));
    match event {
        Event::MeetingEnded { number } => assert_eq!(number, meeting.number),
        other => panic!("unexpected event: {other:?}"),
    }

    // The ended meeting refuses new joins.
    let err = guest
        .join_meeting(meeting.number, None, None)
        .expect_err("a closed meeting cannot be joined");
    assert_eq!(err.code(), "conflict");
}

#[test]
fn a_scheduled_meeting_starts_when_its_host_arrives() {
    let server = Server::new();
    let mut host = connect(&server);
    let mut guest = connect(&server);

    host.register("host@example.com", "Host", "correct horse")
        .expect("host registers");
    guest
        .register("guest@example.com", "Guest", "battery staple")
        .expect("guest registers");

    let options = MeetingOptions {
        waiting_room: false,
        require_passcode: false,
        join_before_host: true,
        ..MeetingOptions::default()
    };
    let meeting = host
        .schedule_meeting("Planning", None, 1_700_000_000_000, 45, options)
        .expect("the meeting is scheduled");
    assert!(!meeting.is_active(), "a scheduled meeting starts waiting");

    // Because `join_before_host` is set, the guest may join first.
    guest
        .join_meeting(meeting.number, None, None)
        .expect("the guest joins before the host");

    host.join_meeting(meeting.number, None, None)
        .expect("the host joins");
    let event = expect_event(&mut guest, |e| matches!(e, Event::MeetingStarted { .. }));
    match event {
        Event::MeetingStarted { number } => assert_eq!(number, meeting.number),
        other => panic!("unexpected event: {other:?}"),
    }

    let (meeting, _) = host
        .get_meeting(meeting.number)
        .expect("the meeting reads back");
    assert!(meeting.is_active());
}

#[test]
fn notes_and_clips_belong_to_their_owner() {
    let server = Server::new();
    let mut alice = connect(&server);
    let mut bob = connect(&server);

    alice
        .register("alice@example.com", "Alice", "correct horse")
        .expect("Alice registers");
    bob.register("bob@example.com", "Bob", "battery staple")
        .expect("Bob registers");

    let (meeting, _) = alice
        .start_instant_meeting("Notes", None, open_options())
        .expect("the meeting starts");

    let note = alice
        .create_note(Some(meeting.number), "follow up with sales")
        .expect("the note is created");
    let edited = alice
        .edit_note(note.id.clone(), "follow up with sales on Friday")
        .expect("the note is edited");
    assert_eq!(edited.body, "follow up with sales on Friday");

    let err = bob
        .edit_note(note.id.clone(), "hijacked")
        .expect_err("another account may not edit the note");
    assert_eq!(err.code(), "forbidden");
    let err = bob
        .delete_note(note.id.clone())
        .expect_err("another account may not delete the note");
    assert_eq!(err.code(), "forbidden");

    assert_eq!(alice.list_notes().expect("notes list").len(), 1);
    assert_eq!(bob.list_notes().expect("notes list").len(), 0);

    let clip = alice
        .start_clip(Some(meeting.number), "demo")
        .expect("the clip starts");
    let done = alice
        .stop_clip(clip.id.clone(), 42, 1024)
        .expect("the clip finishes");
    assert_eq!(done.duration_seconds, 42);
    assert!(done.is_ready());

    let err = bob
        .get_clip(clip.id)
        .expect_err("another account may not read the clip");
    assert_eq!(err.code(), "forbidden");
}

#[test]
fn the_phone_places_and_hangs_up_a_call() {
    let server = Server::new();
    let mut client = connect(&server);
    client
        .register("caller@example.com", "Caller", "correct horse")
        .expect("registration succeeds");

    let call = client.place_call("+15550100").expect("the call is placed");
    assert_eq!(call.peer_number, "+15550100");

    let answered = client
        .answer_call(call.id.clone())
        .expect("the call is answered");
    assert_eq!(answered.state, zoom_core::call::CallState::Connected);

    let hung_up = client
        .hang_up_call(call.id.clone())
        .expect("the call is hung up");
    assert_eq!(hung_up.state, zoom_core::call::CallState::Ended);

    let calls = client.list_calls().expect("calls list");
    assert_eq!(calls.len(), 1);
}

#[test]
fn signing_in_is_required_for_account_scoped_calls() {
    let server = Server::new();
    let mut client = connect(&server);

    let err = client
        .list_meetings()
        .expect_err("an anonymous session has no meetings");
    assert_eq!(err.code(), "forbidden");

    client
        .register("late@example.com", "Late", "correct horse")
        .expect("registration signs the session in");
    client
        .list_meetings()
        .expect("a signed-in session lists its meetings");

    client.logout().expect("logout succeeds");
    let err = client.whoami().expect_err("the session is signed out");
    assert_eq!(err.code(), "forbidden");
}

#[test]
fn a_wrong_password_does_not_sign_the_session_in() {
    let server = Server::new();
    let mut client = connect(&server);
    client
        .register("user@example.com", "User", "correct horse")
        .expect("registration succeeds");
    client.logout().expect("logout succeeds");

    let err = client
        .login("user@example.com", "wrong horse")
        .expect_err("the wrong password is refused");
    assert_eq!(err.code(), "forbidden");

    let user = client
        .login("USER@example.com", "correct horse")
        .expect("an address is matched case-insensitively");
    assert_eq!(user.display_name, "User");
}