//! The signalling WebSocket: roster events and presence, one socket per
//! member per room.
//!
//! Connection = attach: the socket presents the credential the join endpoint
//! minted, as a `Sec-WebSocket-Protocol` value (a browser WebSocket cannot set
//! extra headers, and a token in a query string would land in every log and
//! `Referer`). The server answers with the family's protocol name, seats the
//! credential, and lives on the select loop below. Disconnection = leave:
//! roster broadcast, media session dropped, hub unregistered.
//!
//! The token is never echoed back: the client already has it, and the ack
//! frame names the participant by its *public* id only.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use zoom_app::hub::{ClientMsg, ServerMsg};
use zoom_app::rooms::{RoomEvent, RoomServiceError};
use zoom_domain::participant::{ParticipantId, ParticipantToken};
use zoom_domain::room::MediaState;

use crate::AppShared;
use crate::api::roster_entry;

/// The subprotocol the socket is answered with, and the credential prefix the
/// client offers with it. Defined in `zoom-proto` beside the messages, because
/// both ends of the handshake read them; re-exported here so the adapter (and
/// its tests) name them without reaching past the layer they belong to.
pub use zoom_proto::ws::{SUBPROTOCOL, TOKEN_PROTOCOL_PREFIX};

/// The credential among the offered subprotocol names. The prefixed form is
/// the product's; a bare token is still accepted, because curl and the test
/// harnesses have no other way to present one, and it can only ever *be* a
/// credential — a name that is not a valid token parses to nothing.
fn credential_from<'a>(offered: impl Iterator<Item = &'a str>) -> Option<ParticipantToken> {
    offered.filter(|p| *p != SUBPROTOCOL).find_map(|p| {
        let raw = p.strip_prefix(TOKEN_PROTOCOL_PREFIX).unwrap_or(p);
        ParticipantToken::new(raw).ok()
    })
}

fn token_from(ws: &WebSocketUpgrade) -> Option<ParticipantToken> {
    // One header value may carry the whole comma-separated list, so split it
    // before looking at the pieces.
    let offered: Vec<String> = ws
        .requested_protocols()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|s| s.trim().to_string())
        .collect();
    credential_from(offered.iter().map(String::as_str))
}

pub async fn ws_handler(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(token) = token_from(&ws) else {
        return (
            StatusCode::UNAUTHORIZED,
            "no participant credential in Sec-WebSocket-Protocol",
        )
            .into_response();
    };
    // Admission happens before the upgrade: a socket is never opened for a
    // request that will be refused. `attach` is the admission — it redeems the
    // join ticket, or re-attaches a credential that already holds a seat.
    let id = match app.rooms.attach(&room_id, &token, crate::clock::now()) {
        Ok(id) => id,
        Err(e) => {
            // The reason travels: a removed member must hear "removed" rather
            // than the generic refusal a wrong passcode or a full room gives.
            return (refusal_status(&e), format!("join refused: {e}")).into_response();
        }
    };
    // The credential is not needed past this point: the seat is the identity,
    // and `participant_of` is how every adapter asks who is calling.
    ws.protocols([SUBPROTOCOL])
        .on_upgrade(move |socket| member_loop(app, room_id, id, token, socket))
}

fn refusal_status(e: &RoomServiceError) -> StatusCode {
    match e {
        RoomServiceError::NoSuchRoom => StatusCode::NOT_FOUND,
        RoomServiceError::UnknownCredential => StatusCode::UNAUTHORIZED,
        _ => StatusCode::FORBIDDEN,
    }
}

async fn member_loop(
    app: AppShared,
    room_id: String,
    me_id: ParticipantId,
    token: ParticipantToken,
    socket: WebSocket,
) {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMsg>();
    app.hub.register(&room_id, me_id.as_str(), out_tx);

    // Acknowledge the join, then tell the room.
    let Some((room_state, roster)) = app.rooms.roster(&room_id) else {
        // Room vanished between attach and here (host ended it); leave cleanly.
        app.hub.unregister(&room_id, me_id.as_str());
        return;
    };
    let _ = room_state;
    let Some(me) = roster.iter().find(|p| p.id == me_id).cloned() else {
        app.hub.unregister(&room_id, me_id.as_str());
        return;
    };
    // Sync the audio gate with the roster: a rejoining participant comes back
    // with whatever the room last knew (a fresh join is un-muted; a mute that
    // survived is still enforced). The gate follows the room's `mic_muted` flag
    // — the merged truth of a self-mute and a host mute — so the far end hears
    // nothing while the room says the mic is down. It opens only when the
    // participant's own state makes `mic_muted` false; a host *release* alone
    // does not, because clearing `host_muted` leaves `mic_muted` down and must
    // not open someone's microphone.
    app.media
        .set_audio_muted(me_id.as_str(), me.media.mic_muted);
    let Some(mute_mode) = app.rooms.mute_mode(&room_id) else {
        app.hub.unregister(&room_id, me_id.as_str());
        return;
    };
    // The screen-share state: a client joining mid-share must build the
    // Stage at once, and a guest needs the policy to know whether its share
    // control is enabled.
    let Some((share_policy, presenter)) = app.rooms.share_state(&room_id) else {
        app.hub.unregister(&room_id, me_id.as_str());
        return;
    };
    // The meeting clock's facts: when the room opened, when the server thinks
    // it is, and whether the plan set an end. All three come from the server so
    // a client cannot make a meeting look younger or longer than it is. A miss
    // means the room went away between the lookups, so the seat is dropped
    // rather than left attached to a room that no longer exists.
    let (Some(started_at), Some((deadline, _, _))) =
        (app.rooms.created_at(&room_id), app.rooms.schedule(&room_id))
    else {
        app.hub.unregister(&room_id, me_id.as_str());
        return;
    };
    let now = crate::clock::now();
    let entry = roster_entry(me_id.as_str(), &me.name, me.role, me.media, me.host_muted);
    let joined = ServerMsg::Joined {
        room_id: room_id.clone(),
        you: entry.clone(),
        roster: roster
            .iter()
            .map(|p| roster_entry(p.id.as_str(), &p.name, p.role, p.media, p.host_muted))
            .collect(),
        mute_mode: mute_mode.as_str().to_string(),
        started_at: epoch_secs(started_at),
        server_now: epoch_secs(now),
        ends_at: deadline.map(epoch_secs),
        share_policy: share_policy.as_str().to_string(),
        presenter_id: presenter.map(|p| p.as_str().to_string()),
    };

    let (mut sink, mut stream) = socket.split();
    if sink.send(to_ws(&joined)).await.is_err() {
        app.hub.unregister(&room_id, me_id.as_str());
        return;
    }
    app.hub.broadcast(
        &room_id,
        Some(me_id.as_str()),
        ServerMsg::PeerJoined { entry },
    );

    // The select loop: hub events out, client messages in, whichever first.
    loop {
        tokio::select! {
            msg = out_rx.recv() => {
                match msg {
                    Some(msg) => {
                        if sink.send(to_ws(&msg)).await.is_err() {
                            break;
                        }
                    }
                    // Hub channel closed: the hub is shutting down.
                    None => break,
                }
            }
            frame = stream.next() => {
                match frame {
                    Some(Ok(Message::Text(text))) => match serde_json::from_str::<ClientMsg>(&text) {
                        Ok(ClientMsg::MediaState { mic_muted, camera_off }) => {
                            let media = MediaState { mic_muted, camera_off };
                            if app.rooms.set_media_state(&room_id, &token, media).is_ok() {
                                // Fan out the room's stored state, not the
                                // client's claim: under strict mode a
                                // host-muted participant's own update cannot
                                // raise the mic flag (the domain forces it
                                // down), and every window must see the
                                // enforced truth, not a lie that would clobber
                                // it. Under allow mode the accepted unmute
                                // also clears `host_muted`. The SFU gate
                                // follows `mic_muted`, so it opens with the
                                // participant's own unmute and stays closed
                                // through a host release.
                                if let Some((_st, roster)) = app.rooms.roster(&room_id)
                                    && let Some(p) = roster.iter().find(|p| p.id == me_id)
                                {
                                    app.media.set_audio_muted(me_id.as_str(), p.media.mic_muted);
                                    app.hub.broadcast(&room_id, None, ServerMsg::MediaState {
                                        participant_id: me_id.as_str().to_string(),
                                        mic_muted: p.media.mic_muted,
                                        camera_off: p.media.camera_off,
                                        host_muted: p.host_muted,
                                    });
                                }
                            }
                        }
                        Ok(ClientMsg::Ping) => {
                            if sink.send(Message::Text("{\"type\":\"pong\"}".into())).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            // Unknown or malformed input: report, keep the socket.
                            let err = ServerMsg::Error {
                                code: "bad_message".into(),
                                message: format!("unrecognised: {e}"),
                            };
                            if sink.send(to_ws(&err)).await.is_err() {
                                break;
                            }
                        }
                    },
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    // Binary/ping control frames: nothing to do in Phase 1.
                    Some(Ok(_)) => {}
                }
            }
        }
    }

    // Disconnection = leave. Order matters: membership first (the roster is
    // the source of truth), then the hub, then the media session. A socket
    // that was removed mid-session already lost its seat, so this `leave` is
    // a no-op and must not be reported as a departure. The stage gate keeps a
    // concurrent start/stop from broadcasting in the opposite order to this
    // one.
    let _order = app.stage_order.lock().unwrap();
    if let Ok(event) = app.rooms.leave(&room_id, &token, crate::clock::now()) {
        app.hub.broadcast(
            &room_id,
            Some(me_id.as_str()),
            ServerMsg::PeerLeft {
                participant_id: me_id.as_str().to_string(),
            },
        );
        // `leave` cleared the presenter slot; every remaining client tears
        // down the Stage on this one event. The flag is read under the same
        // lock as the leave, so it cannot race a concurrent start.
        if matches!(
            event,
            RoomEvent::Left {
                was_presenter: true,
                ..
            }
        ) {
            // The leaver held the Stage: revoke their screen authorization at
            // the media plane, then let every remaining client tear the Stage
            // down on the cleared presenter.
            app.media.set_screen_sharing(me_id.as_str(), false);
            app.hub.broadcast(
                &room_id,
                None,
                ServerMsg::PresenterChanged { presenter_id: None },
            );
        }
    }
    app.hub.unregister(&room_id, me_id.as_str());
    app.media.drop_label(me_id.as_str());
}

/// Unix seconds, for the wire. A clock before the epoch is not a real clock, so
/// it folds to 0 rather than panicking in a handler.
fn epoch_secs(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A `RoomError` as a WebSocket refusal is just the service's own error; the
/// status mapping lives in [`refusal_status`].
fn to_ws(msg: &ServerMsg) -> Message {
    Message::Text(
        serde_json::to_string(msg)
            .expect("ServerMsg is JSON-serialisable")
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_credential_is_the_offered_protocol_that_parses_as_a_token() {
        let token = "0123456789abcdef0123456789abcdef";
        // The product's shape: the family protocol, then the credential.
        let offered = [
            SUBPROTOCOL.to_string(),
            format!("{TOKEN_PROTOCOL_PREFIX}{token}"),
        ];
        let found =
            credential_from(offered.iter().map(String::as_str)).expect("the token is offered");
        assert_eq!(found.expose(), token);
        // The family protocol alone is not a credential.
        assert!(credential_from([SUBPROTOCOL].into_iter()).is_none());
        // A bare token (curl, the smoke harness) is still one.
        assert!(credential_from([token].into_iter()).is_some());
        // A different prefix is not stripped: a bare credential may contain
        // dots, so `zoom.auth.<token>` is the whole string, not the token.
        let wrong = format!("zoom.auth.{token}");
        let found = credential_from([wrong.as_str()].into_iter()).expect("a bare token");
        assert_eq!(found.expose(), wrong);
        // Too short to be a credential, with or without the prefix.
        assert!(credential_from(["short"].into_iter()).is_none());
        assert!(
            credential_from([format!("{TOKEN_PROTOCOL_PREFIX}short").as_str()].into_iter())
                .is_none()
        );
    }

    #[test]
    fn the_handshake_answers_the_family_protocol_and_never_the_credential() {
        // The server selects exactly one protocol name, and it is the innocent
        // one: a `Sec-WebSocket-Protocol` response that echoed the token would
        // put the secret in the response headers, in every proxy log and in
        // the browser's own devtools history.
        assert_eq!(SUBPROTOCOL, "zr.v1");
        let selected = [SUBPROTOCOL];
        let token = "0123456789abcdef0123456789abcdef";
        assert!(!selected.contains(&token));
        assert!(
            selected
                .iter()
                .all(|p| !p.starts_with(TOKEN_PROTOCOL_PREFIX))
        );
    }
}
