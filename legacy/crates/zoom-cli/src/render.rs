//! One-line renderings of the entities and events the CLI prints.
//!
//! Everything here is deliberately terse and greppable: a fixed prefix per kind
//! of line, `key=value` pairs, and no tables, so the output is easy to diff and
//! easy to read over a terminal that is 80 columns wide.

use zoom_client::Event;
use zoom_core::call::Call;
use zoom_core::chat::{ChatMessage, ChatTarget};
use zoom_core::clip::Clip;
use zoom_core::meeting::Meeting;
use zoom_core::note::Note;
use zoom_core::participant::Participant;
use zoom_core::user::PublicUser;

/// `meeting #123 "Topic" state=active host=u-1 kind=instant duration=60m`
pub fn meeting(m: &Meeting) -> String {
    let passcode = if m.passcode.is_some() { "passcode=set" } else { "passcode=none" };
    format!(
        "meeting #{} \"{}\" state={} kind={} host={} duration={}m scheduled={} {}",
        m.number,
        m.topic,
        m.state.as_str(),
        m.kind.as_str(),
        m.host,
        m.duration_minutes,
        m.scheduled_for,
        passcode,
    )
}

/// `- Ann role=host state=joined user=u-1 mute=off video=on hand=down share=off`
pub fn participant(p: &Participant) -> String {
    let user = match &p.user {
        Some(id) => id.as_str().to_string(),
        None => "guest".to_string(),
    };
    format!(
        "- {} role={} state={} user={} mute={} video={} hand={} share={}",
        p.display_name,
        p.role.as_str(),
        p.state.as_str(),
        user,
        on_off(p.muted),
        on_off(p.video_on),
        if p.hand_raised { "up" } else { "down" },
        on_off(p.screen_sharing),
    )
}

/// `user u-1 "Ann" pmi=123456789 role=member`
pub fn user(u: &PublicUser) -> String {
    format!(
        "user {} \"{}\" pmi={} role={}",
        u.id,
        u.display_name,
        u.personal_meeting_number,
        u.role.as_str()
    )
}

/// `chat [everyone] Ann: hello`
pub fn message(m: &ChatMessage) -> String {
    let target = match &m.target {
        ChatTarget::Everyone => "everyone".to_string(),
        ChatTarget::Direct(id) => format!("to {id}"),
    };
    let retracted = if m.retracted { " (retracted)" } else { "" };
    format!("chat [{target}] {}: {}{retracted}", m.sender_name, m.body)
}

/// `note n-1 "follow up" meeting=#123`
pub fn note(n: &Note) -> String {
    let meeting = match n.meeting {
        Some(number) => format!("#{number}"),
        None => "-".to_string(),
    };
    format!("note {} \"{}\" meeting={}", n.id, n.body, meeting)
}

/// `clip c-1 "demo" state=ready 42s 1024B meeting=#123`
pub fn clip(c: &Clip) -> String {
    let meeting = match c.meeting {
        Some(number) => format!("#{number}"),
        None => "-".to_string(),
    };
    format!(
        "clip {} \"{}\" state={} {}s {}B meeting={}",
        c.id,
        c.title,
        c.state.as_str(),
        c.duration_seconds,
        c.size_bytes,
        meeting
    )
}

/// `call c-1 +15550100 state=ringing direction=outbound`
pub fn call(c: &Call) -> String {
    format!(
        "call {} {} state={} direction={}",
        c.id,
        c.peer_number,
        c.state.as_str(),
        c.direction.as_str()
    )
}

/// A pushed event, as one line beginning with `event`.
pub fn event(e: &Event) -> String {
    match e {
        Event::MeetingStarted { number } => format!("event meeting_started #{number}"),
        Event::MeetingEnded { number } => format!("event meeting_ended #{number}"),
        Event::ParticipantWaiting { number, peer } => {
            format!("event participant_waiting #{number} peer={}", peer_str(peer))
        }
        Event::ParticipantJoined { number, participant } => format!(
            "event participant_joined #{number} name=\"{}\" role={}",
            participant.display_name,
            participant.role.as_str()
        ),
        Event::ParticipantLeft { number, peer } => {
            format!("event participant_left #{number} peer={}", peer_str(peer))
        }
        Event::ChatReceived { message } => format!("event chat_received {}", self::message(message)),
        Event::IncomingCall { call } => format!("event incoming_call {}", self::call(call)),
        Event::CallUpdated { call } => format!("event call_updated {}", self::call(call)),
        Event::ClipReady { clip } => format!("event clip_ready {}", self::clip(clip)),
        Event::Notice { message } => format!("event notice {message}"),
    }
}

fn peer_str(peer: &zoom_proto::ParticipantRef) -> String {
    match peer {
        zoom_proto::ParticipantRef::User(id) => id.to_string(),
        zoom_proto::ParticipantRef::Name(name) => format!("\"{name}\""),
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zoom_core::id::{MeetingNumber, UserId};
    use zoom_core::meeting::{MeetingOptions, ScheduleKind};
    use zoom_core::participant::{MeetingRole, Participant};

    #[test]
    fn a_meeting_renders_its_identity_and_state() {
        let host = UserId::parse("u-1").unwrap();
        let built = Meeting::new(
            MeetingNumber::new(123_456_789).unwrap(),
            host,
            "Standup",
            Some("abcd"),
            ScheduleKind::Instant,
            MeetingOptions::default(),
            1_700_000_000_000,
            60,
            1_700_000_000_000,
        )
        .unwrap();
        let line = meeting(&built);
        assert!(line.starts_with("meeting #123456789 \"Standup\" state=waiting"));
        assert!(line.contains("passcode=set"));
    }

    #[test]
    fn a_participant_renders_its_media_state() {
        let mut p = Participant::new(Some(UserId::parse("u-9").unwrap()), "Ann", MeetingRole::Host)
            .unwrap();
        p.muted = true;
        p.video_on = true;
        let line = participant(&p);
        assert!(line.starts_with("- Ann role=host"));
        assert!(line.contains("mute=on"));
        assert!(line.contains("video=on"));
        assert!(line.contains("share=off"));
    }
}
