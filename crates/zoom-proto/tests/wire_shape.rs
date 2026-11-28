//! The wire, pinned.
//!
//! These assertions are the contract with every shipped client: a field renamed
//! here breaks the browser tab someone left open, and no other test in the tree
//! would notice. They are written as literal JSON, not as "serialize then
//! deserialize the same type", because a type that round-trips itself proves
//! nothing about the name another language will look for.

use serde_json::json;
use zoom_proto::api::*;
use zoom_proto::ws::*;

#[test]
fn mode_is_what_the_shell_reads() {
    let m = Mode {
        auth_mode: "anonymous".into(),
        room_id: RoomIdRules {
            min_len: 6,
            max_len: 32,
            require_all_classes: true,
        },
        display_name_max: 64,
        media_advertise: vec!["192.168.1.20:7000".into(), "127.0.0.1:7000".into()],
        public_base_url: Some("https://192.168.1.20:8443/".into()),
    };
    assert_eq!(
        serde_json::to_value(&m).unwrap(),
        json!({
            "auth_mode": "anonymous",
            "room_id": { "min_len": 6, "max_len": 32, "require_all_classes": true },
            "display_name_max": 64,
            "media_advertise": ["192.168.1.20:7000", "127.0.0.1:7000"],
            "public_base_url": "https://192.168.1.20:8443/"
        })
    );
}

#[test]
fn creating_a_room_defaults_the_optional_fields() {
    // A client that sends only the two required fields is valid: passcode and
    // mute_mode are optional on the way in.
    let c: CreateRoom =
        serde_json::from_value(json!({ "room_id": "abc-def", "display_name": "An" })).unwrap();
    assert_eq!(c.passcode, "");
    assert_eq!(c.mute_mode, None);
}

#[test]
fn a_join_round_trip_carries_the_token_only_when_present() {
    let with_token: JoinRoom =
        serde_json::from_value(json!({ "display_name": "An", "passcode": "", "token": "t0k3n" }))
            .unwrap();
    assert_eq!(with_token.token.as_deref(), Some("t0k3n"));

    let without: JoinRoom = serde_json::from_value(json!({ "display_name": "An" })).unwrap();
    assert_eq!(without.token, None);
    // Absent and null are the same thing to the server, and must be to us too.
    let null: JoinRoom =
        serde_json::from_value(json!({ "display_name": "An", "token": null })).unwrap();
    assert_eq!(null.token, None);
}

#[test]
fn room_state_names_its_fields() {
    let s = RoomStateDto {
        state: "active".into(),
        locked: false,
        ends_at: Some(1_800_000_000),
        ended_by: None,
        mute_mode: "strict".into(),
        share_policy: SharePolicy::HostOnly,
        presenter_id: Some("p1".into()),
    };
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        json!({
            "state": "active",
            "locked": false,
            "ends_at": 1800000000u64,
            "ended_by": null,
            "mute_mode": "strict",
            "share_policy": "host_only",
            "presenter_id": "p1"
        })
    );
    // The field is optional on the way in: a state body that predates screen
    // share (no `share_policy`, no `presenter_id`) still parses, to the default.
    let old: RoomStateDto = serde_json::from_value(json!({
        "state": "active",
        "locked": false,
        "ends_at": null,
        "ended_by": null,
        "mute_mode": "allow"
    }))
    .unwrap();
    assert_eq!(old.share_policy, SharePolicy::All);
    assert_eq!(old.presenter_id, None);
}

#[test]
fn roster_entry_is_snake_case_and_complete() {
    let e = RosterEntry {
        participant_id: "p1".into(),
        name: "An".into(),
        role: "host".into(),
        mic_muted: true,
        camera_off: false,
        host_muted: true,
    };
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({
            "participant_id": "p1", "name": "An", "role": "host",
            "mic_muted": true, "camera_off": false, "host_muted": true
        })
    );
}

#[test]
fn socket_messages_are_tagged_by_type() {
    assert_eq!(
        serde_json::to_value(ClientMsg::MediaState {
            mic_muted: true,
            camera_off: false
        })
        .unwrap(),
        json!({ "type": "media_state", "mic_muted": true, "camera_off": false })
    );
    assert_eq!(
        serde_json::to_value(ClientMsg::Ping).unwrap(),
        json!({ "type": "ping" })
    );

    let v = serde_json::to_value(ServerMsg::Joined {
        room_id: "abc".into(),
        you: RosterEntry {
            participant_id: "p1".into(),
            name: "An".into(),
            role: "guest".into(),
            mic_muted: false,
            camera_off: false,
            host_muted: false,
        },
        roster: vec![],
        mute_mode: "allow".into(),
        started_at: 10,
        server_now: 11,
        ends_at: None,
        share_policy: "all".into(),
        presenter_id: None,
    })
    .unwrap();
    assert_eq!(v["type"], "joined");
    assert_eq!(v["room_id"], "abc");
    assert_eq!(v["you"]["participant_id"], "p1");
    assert_eq!(v["mute_mode"], "allow");
    assert_eq!(v["ends_at"], serde_json::Value::Null);
    assert_eq!(v["share_policy"], "all");
    // `presenter_id` is None, so `skip_serializing_if` omits it entirely.
    assert!(v.get("presenter_id").is_none());
}

#[test]
fn a_joined_frame_from_before_screen_share_parses_to_the_defaults() {
    // A frame from a server that predates screen share carries neither field.
    // It must parse, and read as the product default (`all`, no presenter),
    // rather than fail the socket.
    let m: ServerMsg = serde_json::from_value(json!({
        "type": "joined",
        "room_id": "r",
        "you": {
            "participant_id": "p1",
            "name": "An",
            "role": "guest",
            "mic_muted": false,
            "camera_off": false,
            "host_muted": false
        },
        "roster": [],
        "mute_mode": "allow",
        "started_at": 10,
        "server_now": 11,
        "ends_at": null
    }))
    .unwrap();
    match m {
        ServerMsg::Joined {
            share_policy,
            presenter_id,
            ..
        } => {
            assert_eq!(share_policy, "all");
            assert_eq!(presenter_id, None);
        }
        other => panic!("expected joined, got {other:?}"),
    }
}

#[test]
fn an_offer_names_each_video_m_line() {
    let offer = OfferBody {
        kind: "pub".into(),
        sdp: json!({ "type": "offer", "sdp": "" }),
        wanted: None,
        video_kinds: vec![VideoKind::Camera, VideoKind::Screen],
    };
    let v = serde_json::to_value(&offer).unwrap();
    assert_eq!(v["video_kinds"], json!(["camera", "screen"]));

    // Empty is omitted — the camera-only shape that predates screen share.
    let empty = OfferBody {
        kind: "pub".into(),
        sdp: json!({}),
        wanted: None,
        video_kinds: Vec::new(),
    };
    assert!(
        serde_json::to_value(&empty)
            .unwrap()
            .get("video_kinds")
            .is_none()
    );
}

#[test]
fn an_unknown_event_is_an_error_not_an_empty_message() {
    // The contract a client relies on: a `type` it does not know must fail
    // loudly, so a version skew is visible rather than silently ignored.
    assert!(serde_json::from_value::<ServerMsg>(json!({ "type": "quantum_flux" })).is_err());
}
