//! REST: registration, login, room management, and the SDP exchange.
//!
//! Phase 1's signalling shape (proven in the S2a browser gate): the roster
//! and presence events travel over the WebSocket (`ws.rs`); the SDP offer /
//! answer exchange rides HTTP POST, where the browser's RTCPeerConnection
//! creates the offer and the media thread answers.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use zoom_app::auth::AuthError;
use zoom_app::hub::{RosterEntry, ServerMsg};
use zoom_app::rooms::RoomServiceError;
use zoom_domain::room::{MediaState, MuteMode, Role};
use zoom_domain::user::{DisplayName, UserId};

use zoom_media::sfu::Role as MediaRole;

use crate::{AppShared, COOKIE_NAME};

pub fn router(app: AppShared) -> Router {
    Router::new()
        .route("/api/register", post(register))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/rooms", post(create_room))
        .route("/api/rooms/{room_id}/ws", get(crate::ws::ws_handler))
        .route("/api/rooms/{room_id}/state", get(room_state))
        .route("/api/rooms/{room_id}/roster", get(room_roster))
        .route("/api/rooms/{room_id}/offer", post(offer))
        .route("/api/rooms/{room_id}/switch", post(switch_layer))
        .route("/api/rooms/{room_id}/lock", post(lock_room))
        .route("/api/rooms/{room_id}/mute", post(mute_member))
        .route("/api/rooms/{room_id}/remove", post(remove_member))
        .route("/api/rooms/{room_id}/allow-back", post(allow_back_member))
        .route("/api/rooms/{room_id}/host", post(transfer_host))
        .route("/api/rooms/{room_id}/co-host", post(set_co_host))
        .route("/api/media/stats", get(media_stats))
        .route("/healthz", get(|| async { "ok" }))
        .fallback(get(static_fallback))
        .with_state(app)
}

async fn static_fallback(State(app): State<AppShared>, uri: axum::http::Uri) -> Response {
    crate::staticfiles::serve_from(&app.web_dir, uri.path())
}

// -- helpers -----------------------------------------------------------------

/// Extract this request's session token from the cookie header.
pub(crate) fn token_of(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in raw.split(';') {
        let pair = pair.trim();
        if let Some(value) = pair.strip_prefix(COOKIE_NAME) {
            let value = value.strip_prefix('=')?;
            return Some(value.to_string());
        }
    }
    None
}

fn now() -> std::time::SystemTime {
    crate::clock::now()
}

/// RFC 6265 cookie. `Secure` unconditionally: Phase 1 deployments are TLS
/// (mkcert dev CA, docs/adr/0012) — a cookie that works over plain HTTP is a
/// deployment bug this server refuses to bake in.
fn session_cookie(token: &str, max_age_secs: u64) -> String {
    format!("{COOKIE_NAME}={token}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}")
}

fn clear_cookie() -> String {
    format!("{COOKIE_NAME}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0")
}

fn auth_error_status(e: &AuthError) -> StatusCode {
    match e {
        AuthError::LoginRefused
        | AuthError::UserExists
        | AuthError::BadUserId(_)
        | AuthError::BadPassword(_)
        | AuthError::BadDisplayName(_) => StatusCode::UNPROCESSABLE_ENTITY,
        AuthError::Hash(_) | AuthError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn room_error_status(e: &RoomServiceError) -> StatusCode {
    match e {
        RoomServiceError::Domain(_)
        | RoomServiceError::NoSuchRoom
        | RoomServiceError::PasscodeRequired => StatusCode::FORBIDDEN,
        RoomServiceError::RoomLimit { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        RoomServiceError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn room_error(e: RoomServiceError) -> Response {
    (
        room_error_status(&e),
        Json(serde_json::json!({ "error": e.to_string() })),
    )
        .into_response()
}

/// The authenticated user for this request, or `None` (→ 401).
fn session_user(app: &AppShared, headers: &HeaderMap) -> Option<UserId> {
    let token = token_of(headers)?;
    let session = app.auth.resolve(&token, now())?;
    Some(session.user)
}

// -- auth --------------------------------------------------------------------

#[derive(Deserialize)]
struct Credentials {
    user_id: String,
    password: String,
    #[serde(default)]
    display_name: String,
}

#[derive(Serialize)]
struct Me {
    user_id: String,
    display_name: String,
    plan: String,
    limits: LimitsDto,
}

#[derive(Serialize)]
struct LimitsDto {
    max_room_participants: u32,
    max_live_rooms_per_user: u32,
}

async fn register(
    State(app): State<AppShared>,
    Json(c): Json<Credentials>,
) -> axum::response::Response {
    let name = if c.display_name.is_empty() {
        &c.user_id
    } else {
        &c.display_name
    };
    match app.auth.register(&c.user_id, name, &c.password, now()) {
        Ok(session) => {
            let account = app.auth.account(&session.user);
            reply_session(&session, account.ok().flatten().as_ref())
        }
        Err(e) => {
            let status = auth_error_status(&e);
            (status, Json(serde_json::json!({ "error": e.to_string() }))).into_response()
        }
    }
}

async fn login(
    State(app): State<AppShared>,
    Json(c): Json<Credentials>,
) -> axum::response::Response {
    match app.auth.login(&c.user_id, &c.password, now()) {
        Ok(session) => {
            let account = app.auth.account(&session.user);
            reply_session(&session, account.ok().flatten().as_ref())
        }
        Err(e) => {
            let status = auth_error_status(&e);
            (status, Json(serde_json::json!({ "error": e.to_string() }))).into_response()
        }
    }
}

use axum::response::{IntoResponse, Response};

fn reply_session(
    session: &zoom_domain::session::Session,
    account: Option<&zoom_domain::user::Account>,
) -> Response {
    let ttl = session
        .ttl_left(now())
        .max(std::time::Duration::from_secs(60))
        .as_secs();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::SET_COOKIE,
        session_cookie(session.token.as_str(), ttl).parse().unwrap(),
    );
    match account {
        Some(account) => (
            StatusCode::OK,
            headers,
            Json(serde_json::json!({
                "user_id": account.id.as_str(),
                "display_name": account.name.as_str(),
            })),
        )
            .into_response(),
        None => (StatusCode::OK, headers).into_response(),
    }
}

async fn logout(State(app): State<AppShared>, headers: HeaderMap) -> Response {
    if let Some(token) = token_of(&headers) {
        app.auth.logout(&token);
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::SET_COOKIE, clear_cookie().parse().unwrap());
    (StatusCode::OK, headers).into_response()
}

async fn me(State(app): State<AppShared>, headers: HeaderMap) -> Response {
    let Some(token) = token_of(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(session) = app.auth.resolve(&token, now()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(Some(account)) = app.auth.account(&session.user) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let plan = app.entitle.plan_for(&session.user);
    let me = Me {
        user_id: account.id.as_str().to_string(),
        display_name: account.name.as_str().to_string(),
        plan: plan.id.as_str().to_string(),
        limits: LimitsDto {
            max_room_participants: plan.limits.max_room_participants,
            max_live_rooms_per_user: plan.limits.max_live_rooms_per_user,
        },
    };
    Json(me).into_response()
}

// -- rooms -------------------------------------------------------------------

#[derive(Deserialize)]
struct CreateRoom {
    #[serde(default)]
    passcode: String,
    /// "allow" (default) | "strict" — what a host mute means for the muted
    /// participant (ADR-0018). An unknown value is refused, not guessed.
    #[serde(default)]
    mute_mode: Option<String>,
}

#[derive(Serialize)]
struct RoomCreated {
    room_id: String,
    has_passcode: bool,
}

async fn create_room(
    State(app): State<AppShared>,
    headers: HeaderMap,
    Json(c): Json<CreateRoom>,
) -> Response {
    let Some(token) = token_of(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(session) = app.auth.resolve(&token, now()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if app.auth.account(&session.user).ok().flatten().is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let limits = app.entitle.limits_for(&session.user);
    let mute_mode = match c.mute_mode.as_deref() {
        // The product default: a host mute is a starting point the participant
        // may reverse (ADR-0018). Strict is the opt-in.
        None | Some("") | Some("allow") => MuteMode::Allow,
        Some("strict") => MuteMode::Strict,
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("unknown mute_mode {other:?} (allow | strict)")
                })),
            )
                .into_response();
        }
    };
    match app.rooms.create(
        session.user.clone(),
        if c.passcode.is_empty() {
            None
        } else {
            Some(&c.passcode)
        },
        &limits,
        mute_mode,
        now(),
    ) {
        Ok((id, _event)) => Json(RoomCreated {
            room_id: id.as_str().to_string(),
            has_passcode: !c.passcode.is_empty(),
        })
        .into_response(),
        Err(e) => (
            room_error_status(&e),
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// -- moderation ---------------------------------------------------------------
//
// Every handler here authenticates, then delegates. The permission decision
// (host / co-host / guest, and which target each may touch) is the domain's;
// this layer only chooses the HTTP status and the fan-out.

#[derive(Serialize)]
struct RoomStateDto {
    /// "active" | "ended"
    state: &'static str,
    locked: bool,
    /// Unix seconds, when the plan set a deadline.
    ends_at: Option<u64>,
    /// "host" | "expired", once ended.
    ended_by: Option<&'static str>,
    /// "strict" | "allow" (ADR-0018).
    mute_mode: &'static str,
}

async fn room_state(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(user) = session_user(&app, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // Membership gates the read: a stranger learns nothing about the meeting,
    // not even that it exists.
    let Some((state, roster)) = app.rooms.roster(&room_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !roster.iter().any(|p| p.user == user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some((deadline, locked, ended_by)) = app.rooms.schedule(&room_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(mute_mode) = app.rooms.mute_mode(&room_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(RoomStateDto {
        state: match state {
            zoom_domain::room::RoomState::Active => "active",
            zoom_domain::room::RoomState::Ended => "ended",
        },
        locked,
        ends_at: deadline
            .and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs()),
        ended_by: ended_by.map(|r| match r {
            zoom_domain::room::EndReason::Host => "host",
            zoom_domain::room::EndReason::Expired => "expired",
        }),
        mute_mode: mute_mode.as_str(),
    })
    .into_response()
}

/// The seated members and their roles, for a reconnecting client (and the
/// restart proof): the first thing a member needs after a drop is who is in
/// and with what role, without re-deriving it from WS frames.
async fn room_roster(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(user) = session_user(&app, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some((state, members)) = app.rooms.roster(&room_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !members.iter().any(|p| p.user == user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if state == zoom_domain::room::RoomState::Ended {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(serde_json::json!({
        "members": members
            .iter()
            .map(|p| roster_entry(p.user.as_str(), &p.name, p.role, p.media, p.host_muted))
            .collect::<Vec<_>>(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct LockBody {
    locked: bool,
}

async fn lock_room(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<LockBody>,
) -> Response {
    let Some(user) = session_user(&app, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match app.rooms.set_locked(&room_id, &user, body.locked) {
        Ok(_) => {
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::RoomLocked {
                    locked: body.locked,
                },
            );
            Json(serde_json::json!({ "locked": body.locked })).into_response()
        }
        Err(e) => room_error(e),
    }
}

#[derive(Deserialize)]
struct TargetBody {
    user_id: String,
}

async fn mute_member(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TargetBody>,
) -> Response {
    let Some(user) = session_user(&app, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let target = UserId::new(body.user_id.clone());
    match app.rooms.mute(&room_id, &user, &target) {
        Ok(_) => {
            // Enforcement is two layers, deliberately: the roster message
            // asks the client to mute itself (it switches the control), and
            // the media-plane gate drops the muted publisher's audio on the
            // media thread whether or not the client complied.
            app.media.set_audio_muted(&body.user_id, true);
            if let Some((_state, roster)) = app.rooms.roster(&room_id)
                && let Some(p) = roster.iter().find(|p| p.user == target)
            {
                app.hub.broadcast_all(
                    &room_id,
                    ServerMsg::MediaState {
                        user_id: body.user_id.clone(),
                        mic_muted: p.media.mic_muted,
                        camera_off: p.media.camera_off,
                        host_muted: p.host_muted,
                    },
                );
            }
            Json(serde_json::json!({ "muted": body.user_id })).into_response()
        }
        Err(e) => room_error(e),
    }
}

async fn remove_member(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TargetBody>,
) -> Response {
    let Some(user) = session_user(&app, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let target = UserId::new(body.user_id.clone());
    match app.rooms.remove(&room_id, &user, &target) {
        Ok(_) => {
            // The room learns they are gone, the removed socket is told why,
            // and dropping its sender closes the channel the WS loop selects
            // on (which ends the socket without re-running `leave`).
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::PeerLeft {
                    user_id: body.user_id.clone(),
                },
            );
            app.hub.send_to(
                &room_id,
                &body.user_id,
                ServerMsg::Removed {
                    room_id: room_id.clone(),
                },
            );
            app.hub.unregister(&room_id, &body.user_id);
            app.media.drop_label(&body.user_id);
            Json(serde_json::json!({ "removed": body.user_id })).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// Host-only. Clear a removal (ADR-0017): the user may join again. Nothing
/// to fan out — the removed member's socket was closed at removal time and
/// no other member's state changes.
async fn allow_back_member(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TargetBody>,
) -> Response {
    let Some(user) = session_user(&app, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let target = UserId::new(body.user_id.clone());
    match app.rooms.allow_back(&room_id, &user, &target) {
        Ok(_) => Json(serde_json::json!({ "allowed_back": body.user_id })).into_response(),
        Err(e) => room_error(e),
    }
}

async fn transfer_host(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TargetBody>,
) -> Response {
    let Some(user) = session_user(&app, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let target = UserId::new(body.user_id.clone());
    match app.rooms.transfer_host(&room_id, &user, &target) {
        Ok(_) => {
            // Two roles changed. The previous host is known to be the caller.
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::RoleChanged {
                    user_id: user.as_str().to_string(),
                    role: Role::CoHost.as_str().to_string(),
                },
            );
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::RoleChanged {
                    user_id: body.user_id.clone(),
                    role: Role::Host.as_str().to_string(),
                },
            );
            Json(serde_json::json!({ "host": body.user_id })).into_response()
        }
        Err(e) => room_error(e),
    }
}

#[derive(Deserialize)]
struct CoHostBody {
    user_id: String,
    co_host: bool,
}

async fn set_co_host(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CoHostBody>,
) -> Response {
    let Some(user) = session_user(&app, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let target = UserId::new(body.user_id.clone());
    match app
        .rooms
        .set_co_host(&room_id, &user, &target, body.co_host)
    {
        Ok(_) => {
            let role = if body.co_host {
                Role::CoHost
            } else {
                Role::Guest
            };
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::RoleChanged {
                    user_id: body.user_id.clone(),
                    role: role.as_str().to_string(),
                },
            );
            Json(serde_json::json!({ "user_id": body.user_id, "role": role.as_str() }))
                .into_response()
        }
        Err(e) => room_error(e),
    }
}

// -- media -------------------------------------------------------------------

/// The browser's SDP offer. `kind` picks the session shape: one browser has
/// one publisher session ("pub") and one subscriber session ("sub"), the
/// layout the S2a gate validated.
#[derive(Deserialize)]
struct OfferBody {
    kind: String,
    /// str0m's SdpOffer, as produced by `RTCPeerConnection.createOffer`.
    sdp: serde_json::Value,
}

async fn offer(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<OfferBody>,
) -> Response {
    let Some(token) = token_of(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(session) = app.auth.resolve(&token, now()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // Membership is the authorisation for media: no roster entry, no SDP.
    let Some((state, roster)) = app.rooms.roster(&room_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if state != zoom_domain::room::RoomState::Active {
        return (StatusCode::FORBIDDEN, "room ended").into_response();
    }
    let members: Vec<String> = roster.iter().map(|p| p.user.as_str().to_string()).collect();
    if !members.contains(&session.user.as_str().to_string()) {
        return StatusCode::FORBIDDEN.into_response();
    }

    let Ok(offer) = serde_json::from_value::<zoom_media::sfu::SdpOffer>(body.sdp.clone()) else {
        return (StatusCode::BAD_REQUEST, "unparseable SDP offer").into_response();
    };
    let label = session.user.as_str().to_string();
    // str0m serialises SdpAnswer as {type:"answer", sdp} — a valid
    // RTCSessionDescriptionInit, so the browser passes it straight into
    // setRemoteDescription. No wrapper around it.
    match body.kind.as_str() {
        "pub" => match app.media.accept(offer, MediaRole::Pub, label, vec![]).await {
            Ok(answer) => Json(answer).into_response(),
            Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
        },
        "sub" => {
            // The server decides what the subscriber receives: every *other*
            // member's stream, in roster order. A client cannot subscribe to
            // a member it should not see.
            let wanted: Vec<String> = members
                .into_iter()
                .filter(|u| *u != session.user.as_str())
                .collect();
            if wanted.is_empty() {
                return (StatusCode::UNPROCESSABLE_ENTITY, "nobody to subscribe to")
                    .into_response();
            }
            match app.media.accept(offer, MediaRole::Sub, label, wanted).await {
                Ok(answer) => Json(answer).into_response(),
                Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
            }
        }
        other => (
            StatusCode::BAD_REQUEST,
            format!("kind must be pub or sub, got {other:?}"),
        )
            .into_response(),
    }
}

async fn media_stats(State(app): State<AppShared>, headers: HeaderMap) -> Response {
    let Some(token) = token_of(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if app.auth.resolve(&token, now()).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(app.media.stats()).into_response()
}

/// Force one member's video layer (the drill/gate path for a real Chrome
/// encoder swap mid-stream). Host-only: the person who created the room
/// steers quality for now; a per-participant quality UI arrives later and
/// will reuse exactly this seam.
#[derive(Deserialize)]
struct SwitchBody {
    /// The subscriber whose layer is forced (their user id).
    user_id: String,
    /// `q` (low) or `h` (high) — the SFU's rid names.
    to: String,
}

async fn switch_layer(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<SwitchBody>,
) -> Response {
    let Some(token) = token_of(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(session) = app.auth.resolve(&token, now()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };

    // Authorisation: only the room's host may force a layer.
    let Some((_state, roster)) = app.rooms.roster(&room_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let requester = roster.iter().find(|p| p.user == session.user);
    let is_host = requester.is_some_and(|p| p.role == zoom_domain::room::Role::Host);
    if !is_host {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(target) = roster.iter().find(|p| p.user.as_str() == body.user_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let _ = target;

    let Some(to) = zoom_media::Layer::from_rid(&body.to) else {
        return (StatusCode::BAD_REQUEST, "to must be 'q' or 'h'").into_response();
    };
    match app.media.force_layer(&body.user_id, to).await {
        Ok(changed) => Json(serde_json::json!({ "changed": changed })).into_response(),
        Err(e) => (StatusCode::CONFLICT, e).into_response(),
    }
}

/// The roster line for one participant (shared with the WS handler).
pub(crate) fn roster_entry(
    user_id: &str,
    name: &DisplayName,
    role: Role,
    media: MediaState,
    host_muted: bool,
) -> RosterEntry {
    RosterEntry {
        user_id: user_id.to_string(),
        name: name.as_str().to_string(),
        role: match role {
            Role::Host => "host".to_string(),
            Role::CoHost => "cohost".to_string(),
            Role::Guest => "guest".to_string(),
        },
        mic_muted: media.mic_muted,
        camera_off: media.camera_off,
        host_muted,
    }
}
