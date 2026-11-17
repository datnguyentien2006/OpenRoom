//! The signalling WebSocket: roster events and presence, one socket per
//! member per room.
//!
//! Connection = join: the socket authenticates by session cookie, joins the
//! room (passcode in the query string — a browser WebSocket cannot carry
//! extra headers), then lives on the select loop below. Disconnection =
//! leave: roster broadcast, media session dropped, hub unregistered.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;
use zoom_app::hub::{ClientMsg, ServerMsg};
use zoom_domain::room::MediaState;
use zoom_domain::user::{DisplayName, UserId};

use crate::AppShared;
use crate::api::{roster_entry, token_of};

#[derive(Deserialize)]
pub struct WsQuery {
    #[serde(default)]
    pub passcode: String,
}

pub async fn ws_handler(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    Query(q): Query<WsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // Auth + admission happen before the upgrade; a socket is never opened
    // for a request that will be refused.
    let Some(token) = token_of(&headers) else {
        return (StatusCode::UNAUTHORIZED, "no session cookie").into_response();
    };
    let now = crate::clock::now();
    let Some(session) = app.auth.resolve(&token, now) else {
        return (StatusCode::UNAUTHORIZED, "session expired").into_response();
    };
    let Ok(Some(account)) = app.auth.account(&session.user) else {
        return (StatusCode::UNAUTHORIZED, "account gone").into_response();
    };
    let passcode = if q.passcode.is_empty() {
        None
    } else {
        Some(q.passcode.as_str())
    };
    // Note what is absent: the joiner's entitlements. The room's cap was fixed
    // when the host created it (ADR-0015); a caller with a bigger plan cannot
    // argue themselves into a smaller room.
    if let Err(e) = app.rooms.join(
        &room_id,
        session.user.clone(),
        account.name.clone(),
        passcode,
        now,
    ) {
        return (StatusCode::FORBIDDEN, format!("join refused: {e}")).into_response();
    }

    ws.on_upgrade(move |socket| member_loop(app, room_id, session.user, account.name, socket))
}

async fn member_loop(
    app: AppShared,
    room_id: String,
    user: UserId,
    name: DisplayName,
    socket: WebSocket,
) {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMsg>();
    app.hub.register(&room_id, user.as_str(), out_tx);

    // Acknowledge the join, then tell the room.
    let Some((room_state, roster)) = app.rooms.roster(&room_id) else {
        // Room vanished between join and here (host ended it); leave cleanly.
        app.hub.unregister(&room_id, user.as_str());
        return;
    };
    let _ = room_state;
    let Some(me) = roster.iter().find(|p| p.user == user) else {
        app.hub.unregister(&room_id, user.as_str());
        return;
    };
    // Sync the audio gate with the roster: a rejoining participant comes back
    // with whatever the room last knew (a fresh join is un-muted; a host mute
    // that survived is still enforced). The gate follows `host_muted`, not
    // the mic flag: under allow mode the guest's own mute is their choice and
    // must not be gated at the SFU.
    app.media.set_audio_muted(user.as_str(), me.host_muted);
    let Some(mute_mode) = app.rooms.mute_mode(&room_id) else {
        app.hub.unregister(&room_id, user.as_str());
        return;
    };
    let joined = ServerMsg::Joined {
        room_id: room_id.clone(),
        you: roster_entry(user.as_str(), &name, me.role, me.media, me.host_muted),
        roster: roster
            .iter()
            .map(|p| roster_entry(p.user.as_str(), &p.name, p.role, p.media, p.host_muted))
            .collect(),
        mute_mode: mute_mode.as_str().to_string(),
    };
    let entry = roster_entry(user.as_str(), &name, me.role, me.media, me.host_muted);

    let (mut sink, mut stream) = socket.split();
    if sink.send(to_ws(&joined)).await.is_err() {
        app.hub.unregister(&room_id, user.as_str());
        return;
    }
    app.hub.broadcast(
        &room_id,
        Some(user.as_str()),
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
                            if app.rooms.set_media_state(&room_id, &user, media).is_ok() {
                                // Fan out the room's stored state, not the
                                // client's claim: under strict mode a
                                // host-muted participant's own update cannot
                                // raise the mic flag (the domain forces it
                                // down), and every window must see the
                                // enforced truth, not a lie that would clobber
                                // it. Under allow mode the accepted unmute
                                // also clears `host_muted`, and the SFU gate
                                // is released with it.
                                if let Some((_st, roster)) = app.rooms.roster(&room_id)
                                    && let Some(p) =
                                        roster.iter().find(|p| p.user == user)
                                {
                                    app.media.set_audio_muted(user.as_str(), p.host_muted);
                                    app.hub.broadcast(&room_id, None, ServerMsg::MediaState {
                                        user_id: user.as_str().to_string(),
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
    // the source of truth), then the hub, then the media session.
    if app.rooms.leave(&room_id, &user).is_ok() {
        app.hub.broadcast(
            &room_id,
            Some(user.as_str()),
            ServerMsg::PeerLeft {
                user_id: user.as_str().to_string(),
            },
        );
    }
    app.hub.unregister(&room_id, user.as_str());
    app.media.drop_label(user.as_str());
}

fn to_ws(msg: &ServerMsg) -> Message {
    Message::Text(
        serde_json::to_string(msg)
            .expect("ServerMsg is JSON-serialisable")
            .into(),
    )
}
