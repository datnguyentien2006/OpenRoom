//! Breakout-room control plane: Host-authorised mutations, member actions,
//! and the fan-out from the service's effects to WebSocket sockets and the
//! SFU reliable data channel.
//!
//! The service decides policy and state; this adapter only authenticates the
//! bearer credential, maps refusals to statuses, and delivers the effects to
//! whoever is seated wherever in the meeting tree.

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use openroom_app::breakout::BreakoutEffects;
use openroom_app::hub::ServerMsg;
use openroom_domain::participant::ParticipantId;
use openroom_proto::breakout::*;

use crate::api::{bearer, json_error, room_error};
use crate::{AppShared, clock};

/// The caller's participant credential, or the 401 response to return.
macro_rules! require_bearer {
    ($headers:expr) => {
        match bearer($headers) {
            Some(token) => token,
            None => {
                return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
            }
        }
    };
}

/// Deliver one service effect set: tree state and individual directives over
/// WS (plus a fresh authoritative snapshot for every seated member so a peer
/// mid-handshake cannot miss it), server-authored binary frames over `or-rel`,
/// and room-end notices to reaped child rooms.
pub fn fanout_effects(app: &AppShared, effects: BreakoutEffects) {
    let tree_rooms = effects.tree_rooms.clone();
    let had_tree = effects.tree.is_some();
    if let Some(tree) = effects.tree {
        for room in &tree_rooms {
            app.hub
                .broadcast_all(room, ServerMsg::BreakoutTree { tree: tree.clone() });
        }
    }
    for (pid, directive) in effects.moves {
        if let Some(room) = app.rooms.room_of_participant(&pid)
            && app
                .hub
                .send_to(&room, pid.as_str(), ServerMsg::BreakoutMove { directive })
        {
            tracing::debug!(participant = %pid.as_str(), room = %room, "breakout move directive delivered");
        }
    }
    if let Some(a) = effects.announcement {
        for room in &tree_rooms {
            app.hub.broadcast_all(
                room,
                ServerMsg::BreakoutAnnouncement {
                    session_id: a.session_id,
                    seq: a.seq,
                    sender_id: a.sender_id,
                    text: a.text.clone(),
                },
            );
        }
        tracing::debug!(
            session_id = a.session_id,
            seq = a.seq,
            rooms = tree_rooms.len(),
            "breakout announcement broadcast"
        );
    }
    if let Some(h) = effects.help
        && let Some(room) = app.rooms.room_of_participant(&h.host_id)
        && app.hub.send_to(
            &room,
            h.host_id.as_str(),
            ServerMsg::BreakoutHelp {
                session_id: h.session_id,
                room_index: h.room_index,
                requester_id: h.requester_id,
                requester_name: h.requester_name.clone(),
            },
        )
    {
        tracing::info!(
            room_index = h.room_index,
            requester = %h.requester_name,
            host_room = %room,
            "breakout help request delivered to host"
        );
    }
    for room in &effects.ended_rooms {
        app.hub.broadcast_all(room, ServerMsg::RoomEnded);
    }
    for (rooms, bytes) in effects.binary {
        app.media.broadcast_reliable(&rooms, &bytes);
    }
    if had_tree {
        let now = clock::now();
        let mut seen: HashSet<ParticipantId> = HashSet::new();
        for room in &tree_rooms {
            let Some((_state, roster)) = app.rooms.roster(room) else {
                continue;
            };
            for p in roster {
                if !seen.insert(p.id.clone()) {
                    continue;
                }
                let snap = app.rooms.breakout_snapshot_at(room, &p.id, now);
                if let Some(actual) = app.rooms.room_of_participant(&p.id) {
                    app.hub.send_to(
                        &actual,
                        p.id.as_str(),
                        ServerMsg::BreakoutSnapshot { snapshot: snap },
                    );
                }
            }
        }
    }
}

// -- handlers ---------------------------------------------------------------

/// `GET /api/rooms/{room_id}/breakout`: the authoritative snapshot for the
/// caller, wherever in the tree they sit.
pub async fn breakout_status(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = require_bearer!(&headers);
    if !app.rooms.room_exists(&room_id) {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    }
    match app.rooms.breakout_status(&room_id, &token, clock::now()) {
        Some(snapshot) => Json(snapshot).into_response(),
        None => json_error(StatusCode::FORBIDDEN, "not a member of this meeting"),
    }
}

/// `POST /api/rooms/{room_id}/breakout/open` (host only).
pub async fn breakout_open(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<BreakoutOpenRequest>,
) -> Response {
    let token = require_bearer!(&headers);
    match app
        .rooms
        .breakout_open(&room_id, &token, &req, clock::now())
    {
        Ok((snapshot, effects)) => {
            tracing::info!(
                parent = %room_id,
                session_id = snapshot.session_id,
                rooms = req.room_count,
                "breakout session opened"
            );
            fanout_effects(&app, effects);
            Json(snapshot).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// `POST /api/rooms/{room_id}/breakout/move` (host only).
pub async fn breakout_move(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<BreakoutMoveRequest>,
) -> Response {
    let token = require_bearer!(&headers);
    match app
        .rooms
        .breakout_move(&room_id, &token, &req, clock::now())
    {
        Ok(effects) => {
            let tree = effects.tree.clone();
            tracing::info!(
                parent = %room_id,
                target = %req.participant_id,
                room_index = req.room_index,
                "host moved a breakout participant"
            );
            fanout_effects(&app, effects);
            Json(tree).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// `POST /api/rooms/{room_id}/breakout/join` (self-select, return, host hop).
pub async fn breakout_join(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<BreakoutJoinRequest>,
) -> Response {
    let token = require_bearer!(&headers);
    match app
        .rooms
        .breakout_join(&room_id, &token, &req, clock::now())
    {
        Ok(effects) => {
            let tree = effects.tree.clone();
            fanout_effects(&app, effects);
            Json(tree).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// `POST /api/rooms/{room_id}/breakout/announce` (host only).
pub async fn breakout_announce(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<BreakoutAnnounceRequest>,
) -> Response {
    let token = require_bearer!(&headers);
    match app
        .rooms
        .breakout_announce(&room_id, &token, &req.text, clock::now())
    {
        Ok(effects) => {
            fanout_effects(&app, effects);
            Json(serde_json::json!({ "sent": true })).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// `POST /api/rooms/{room_id}/breakout/help` (a member seated in a breakout).
pub async fn breakout_help(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = require_bearer!(&headers);
    match app.rooms.breakout_help(&room_id, &token, clock::now()) {
        Ok(effects) => {
            fanout_effects(&app, effects);
            Json(serde_json::json!({ "sent": true })).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// `POST /api/rooms/{room_id}/breakout/extend` (host only).
pub async fn breakout_extend(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<BreakoutExtendRequest>,
) -> Response {
    let token = require_bearer!(&headers);
    match app
        .rooms
        .breakout_extend(&room_id, &token, req.added_secs, clock::now())
    {
        Ok(effects) => {
            let tree = effects.tree.clone();
            fanout_effects(&app, effects);
            Json(tree).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// `POST /api/rooms/{room_id}/breakout/close` (host only).
pub async fn breakout_close(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<BreakoutCloseRequest>,
) -> Response {
    let token = require_bearer!(&headers);
    match app
        .rooms
        .breakout_close(&room_id, &token, &req, clock::now())
    {
        Ok(effects) => {
            let tree = effects.tree.clone();
            fanout_effects(&app, effects);
            Json(tree).into_response()
        }
        Err(e) => room_error(e),
    }
}
