//! REST: rooms, admission, moderation, and the SDP exchange.
//!
//! Phase 1's signalling shape (proven in the S2a browser gate): the roster
//! and presence events travel over the WebSocket (`ws.rs`); the SDP offer /
//! answer exchange rides HTTP POST, where the browser's RTCPeerConnection
//! creates the offer and the media thread answers.
//!
//! # Who is calling
//!
//! There is no session for a participant. A participant presents the credential
//! the server minted for it — `Authorization: Bearer <token>` — and the room
//! resolves it (`RoomService::participant_of`). The role is then read from room
//! state, never from a header, a display name or a client flag: a client that
//! says "I am the host" is saying nothing.
//!
//! Accounts (ADRs 0015/0019) are a *creation* feature, not a room feature: in
//! accounts mode an account must be logged in to create a room and the room
//! records it, but the people who join it are still anonymous participants with
//! tokens. In anonymous mode the account endpoints do not exist at all.

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use zoom_app::auth::AuthError;
use zoom_app::hub::{RosterEntry, ServerMsg};
use zoom_app::rooms::{NewRoom, RoomServiceError};
use zoom_domain::participant::{ParticipantId, ParticipantToken};
use zoom_domain::room::{EndReason, MediaState, MuteMode, Role, RoomId, RoomState};
use zoom_domain::user::{DisplayName, UserId};

use zoom_media::sfu::Role as MediaRole;

use crate::{AppShared, COOKIE_NAME};

pub fn router(app: AppShared) -> Router {
    let mut r = Router::new()
        .route("/api/rooms", post(create_room))
        .route("/api/rooms/{room_id}/join", post(join_room))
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
        .route("/api/mode", get(mode))
        .route("/healthz", get(|| async { "ok" }));
    // The account surface exists only in accounts mode. In anonymous mode the
    // paths answer plainly instead of falling through to the SPA shell, which
    // would look like a working sign-up page that silently does nothing.
    if app.auth_mode == crate::AuthMode::Accounts {
        r = r
            .route("/api/register", post(register))
            .route("/api/login", post(login))
            .route("/api/logout", post(logout))
            .route("/api/me", get(me));
    } else {
        r = r
            .route("/api/register", post(accounts_disabled))
            .route("/api/login", post(accounts_disabled))
            .route("/api/logout", post(accounts_disabled))
            .route("/api/me", get(accounts_disabled));
    }
    r.fallback(get(static_fallback)).with_state(app)
}

async fn static_fallback(State(app): State<AppShared>, uri: axum::http::Uri) -> Response {
    crate::staticfiles::serve_from(&app.web_dir, uri.path())
}

/// What the shell needs to know before it paints: whether this deployment has
/// accounts, and the room-ID rules it must mirror in its hint text.
///
/// The web client reads this instead of probing `/api/me`: in anonymous mode
/// that endpoint is a 404 by design, and guessing "signed out" from a 404 is
/// how the sign-in screen ended up covering a product that has no sign-in.
#[derive(Serialize)]
struct Mode {
    auth_mode: &'static str,
    room_id: RoomIdRules,
    /// The domain's `DisplayName` cap, so the form can refuse what the server
    /// would refuse instead of round-tripping to be told.
    display_name_max: usize,
}

#[derive(Serialize)]
struct RoomIdRules {
    min_len: usize,
    max_len: usize,
    require_all_classes: bool,
}

async fn mode(State(app): State<AppShared>) -> Json<Mode> {
    Json(Mode {
        auth_mode: app.auth_mode.as_str(),
        room_id: RoomIdRules {
            min_len: app.room_id_policy.min_len,
            max_len: app.room_id_policy.max_len,
            require_all_classes: app.room_id_policy.require_all_classes,
        },
        display_name_max: 64,
    })
}

async fn accounts_disabled() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({
            "error": "accounts are not enabled in this deployment (auth_mode = anonymous)"
        })),
    )
        .into_response()
}

// -- helpers -----------------------------------------------------------------

/// Extract this request's account session token from the cookie header. Only
/// accounts mode has sessions; a participant's credential is not a cookie.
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

/// The participant credential of this request, when the header is present and
/// shaped like a token. Absent, malformed and unknown are all "no credential";
/// only the caller of this function decides which status that earns.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<ParticipantToken> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let raw = raw.strip_prefix("Bearer ")?;
    ParticipantToken::new(raw.trim()).ok()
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

fn json_error(status: StatusCode, msg: impl std::fmt::Display) -> Response {
    (
        status,
        Json(serde_json::json!({ "error": msg.to_string() })),
    )
        .into_response()
}

/// 429 with the reason and when to retry. The window is a minute, so the retry
/// hint is the window rather than a computed remainder: the client is a person
/// who typed too fast, not a scheduler.
fn too_many(what: &str) -> Response {
    let mut res = json_error(
        StatusCode::TOO_MANY_REQUESTS,
        format!("too many {what} from this address; try again in a minute"),
    );
    res.headers_mut()
        .insert(header::RETRY_AFTER, "60".parse().expect("a number"));
    res
}

/// A refusal, boxed: `Result<_, Response>` would make every helper that can
/// refuse at least 128 bytes wide on every return, allocated or not
/// (`clippy::result_large_err`). The allocation happens exactly when there is
/// something to say.
fn refusal(status: StatusCode, msg: impl std::fmt::Display) -> Box<Response> {
    Box::new(json_error(status, msg))
}

/// The status a refusal earns. The distinctions are the client's: "join again"
/// (credential unknown), "you were removed" (403 with the domain's wording),
/// "that room is over" (410), "that room is full" (409).
fn room_error_status(e: &RoomServiceError) -> StatusCode {
    match e {
        RoomServiceError::NoSuchRoom => StatusCode::NOT_FOUND,
        RoomServiceError::RoomIdInUse => StatusCode::CONFLICT,
        RoomServiceError::RoomLimit { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        RoomServiceError::ServerAtCapacity { .. } => StatusCode::SERVICE_UNAVAILABLE,
        RoomServiceError::PasscodeRequired => StatusCode::FORBIDDEN,
        RoomServiceError::UnknownCredential => StatusCode::UNAUTHORIZED,
        RoomServiceError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
        RoomServiceError::Domain(zoom_domain::room::RoomError::RoomEnded) => StatusCode::GONE,
        RoomServiceError::Domain(zoom_domain::room::RoomError::RoomFull { .. }) => {
            StatusCode::CONFLICT
        }
        RoomServiceError::Domain(_) => StatusCode::FORBIDDEN,
    }
}

fn room_error(e: RoomServiceError) -> Response {
    json_error(room_error_status(&e), e)
}

/// The authenticated account for this request, or `None` (→ 401). Accounts
/// mode only: this is the *creator's* identity, not a participant's.
fn session_user(app: &AppShared, headers: &HeaderMap) -> Option<UserId> {
    let token = token_of(headers)?;
    let session = app.auth.resolve(&token, now())?;
    Some(session.user)
}

/// The caller's seat in this room, or the response that refuses them.
///
/// Order matters: no credential at all is 401 (get one), a credential the room
/// does not seat is 403 (you are not in this room). An unknown room is 404
/// before either, because "there is no such meeting" is true whatever the
/// caller holds.
fn caller(
    app: &AppShared,
    room_id: &str,
    headers: &HeaderMap,
) -> Result<ParticipantId, Box<Response>> {
    let Some(token) = bearer(headers) else {
        return Err(refusal(
            StatusCode::UNAUTHORIZED,
            "no participant credential (Authorization: Bearer <token>)",
        ));
    };
    if !app.rooms.room_exists(room_id) {
        return Err(refusal(StatusCode::NOT_FOUND, "no such room"));
    }
    match app.rooms.participant_of(room_id, &token) {
        Some(id) => Ok(id),
        None => Err(refusal(StatusCode::FORBIDDEN, "not a member of this room")),
    }
}

fn mute_mode_of(raw: Option<&str>) -> Result<MuteMode, Box<Response>> {
    match raw {
        // The product default: a host mute is a starting point the participant
        // may reverse (ADR-0018). Strict is the opt-in.
        None | Some("") | Some("allow") => Ok(MuteMode::Allow),
        Some("strict") => Ok(MuteMode::Strict),
        Some(other) => Err(refusal(
            StatusCode::BAD_REQUEST,
            format!("unknown mute_mode {other:?} (allow | strict)"),
        )),
    }
}

// -- auth (accounts mode) ----------------------------------------------------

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

async fn register(State(app): State<AppShared>, Json(c): Json<Credentials>) -> Response {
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
        Err(e) => json_error(auth_error_status(&e), e),
    }
}

async fn login(State(app): State<AppShared>, Json(c): Json<Credentials>) -> Response {
    match app.auth.login(&c.user_id, &c.password, now()) {
        Ok(session) => {
            let account = app.auth.account(&session.user);
            reply_session(&session, account.ok().flatten().as_ref())
        }
        Err(e) => json_error(auth_error_status(&e), e),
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
    Json(Me {
        user_id: account.id.as_str().to_string(),
        display_name: account.name.as_str().to_string(),
        plan: plan.id.as_str().to_string(),
        limits: LimitsDto {
            max_room_participants: plan.limits.max_room_participants,
            max_live_rooms_per_user: plan.limits.max_live_rooms_per_user,
        },
    })
    .into_response()
}

// -- rooms -------------------------------------------------------------------

#[derive(Deserialize)]
struct CreateRoom {
    /// The ID the host typed. Validated and normalised by the domain under the
    /// deployment's policy; never generated for them.
    room_id: String,
    /// The host's display name. Free text; duplicates are allowed.
    display_name: String,
    #[serde(default)]
    passcode: String,
    /// "allow" (default) | "strict" — what a host mute means for the muted
    /// participant (ADR-0018). An unknown value is refused, not guessed.
    #[serde(default)]
    mute_mode: Option<String>,
}

/// What a client needs to act as the participant it just became. The token is
/// the one place a credential leaves the server, and it goes to its owner.
#[derive(Serialize)]
struct Issued {
    room_id: String,
    participant_id: String,
    token: String,
    has_passcode: bool,
}

async fn create_room(
    State(app): State<AppShared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(c): Json<CreateRoom>,
) -> Response {
    // The attempt is counted before anything else, so a flood costs one map
    // lookup even when every request is malformed.
    if !app.rate.allow_create(peer.ip(), app.rate_clock.now()) {
        return too_many("room creation attempts");
    }
    // In accounts mode the creator must be logged in: the plan and the live
    // room quota are the account's. In anonymous mode there is no account, so
    // the deployment's default plan applies and no per-creator quota exists.
    let (created_by, limits) = match app.auth_mode {
        crate::AuthMode::Anonymous => (None, app.entitle.default_plan().limits),
        crate::AuthMode::Accounts => {
            let Some(user) = session_user(&app, &headers) else {
                return json_error(StatusCode::UNAUTHORIZED, "log in to create a room");
            };
            let limits = app.entitle.limits_for(&user);
            (Some(user), limits)
        }
    };

    let room_id = match RoomId::parse(&c.room_id, &app.room_id_policy) {
        Ok(id) => id,
        Err(e) => return json_error(StatusCode::UNPROCESSABLE_ENTITY, e),
    };
    let name = match DisplayName::new(c.display_name.clone()) {
        Ok(n) => n,
        Err(e) => return json_error(StatusCode::UNPROCESSABLE_ENTITY, e),
    };
    let mute_mode = match mute_mode_of(c.mute_mode.as_deref()) {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let passcode = if c.passcode.is_empty() {
        None
    } else {
        Some(c.passcode.as_str())
    };

    match app.rooms.create(
        NewRoom {
            id: room_id,
            created_by: created_by.as_ref(),
            host_name: name,
            passcode,
            mute_mode,
        },
        &limits,
        now(),
    ) {
        Ok((creation, _event)) => Json(Issued {
            room_id: creation.room_id.as_str().to_string(),
            participant_id: creation.participant_id.as_str().to_string(),
            token: creation.token.expose().to_string(),
            has_passcode: passcode.is_some(),
        })
        .into_response(),
        Err(e) => room_error(e),
    }
}

#[derive(Deserialize)]
struct JoinRoom {
    display_name: String,
    #[serde(default)]
    passcode: String,
    /// The credential this client already holds, when it is coming back: a
    /// refreshed tab, a reconnect, or a member whose removal it has not heard
    /// about yet (the third case is why it is presented at all).
    #[serde(default)]
    token: Option<String>,
}

/// Admit a newcomer, or readmit a returning one, and hand back a credential.
///
/// The seat itself is created when the socket attaches (`RoomService::attach`),
/// so a client that never opens its socket holds a ticket and nothing else.
async fn join_room(
    State(app): State<AppShared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(room_id): Path<String>,
    Json(c): Json<JoinRoom>,
) -> Response {
    // Two budgets, in this order: the cheap total first, then the strict one
    // for this room. A successful join spends neither the strict budget nor a
    // failure, so a whole meeting arriving from one address is not a flood —
    // see the module docs on `ratelimit`.
    let now = now();
    // The limiter has its own clock: a test pins it so the fixed-minute window
    // is a fact rather than a race. The ticket below still uses the server's.
    let rate_now = app.rate_clock.now();
    if !app.rate.allow_join_attempt(peer.ip(), rate_now) {
        return too_many("join attempts");
    }
    if app
        .rate
        .failed_joins_exhausted(peer.ip(), &room_id, rate_now)
    {
        return too_many("failed join attempts for this room");
    }
    let name = match DisplayName::new(c.display_name.clone()) {
        Ok(n) => n,
        Err(e) => return json_error(StatusCode::UNPROCESSABLE_ENTITY, e),
    };
    let presented = match c.token.as_deref() {
        None | Some("") => None,
        Some(raw) => match ParticipantToken::new(raw) {
            Ok(t) => Some(t),
            Err(e) => return json_error(StatusCode::UNPROCESSABLE_ENTITY, e),
        },
    };
    let passcode = if c.passcode.is_empty() {
        None
    } else {
        Some(c.passcode.as_str())
    };
    match app
        .rooms
        .issue(&room_id, name, passcode, presented.as_ref(), now)
    {
        Ok(ticket) => Json(Issued {
            room_id: room_id.clone(),
            participant_id: ticket.participant_id.as_str().to_string(),
            token: ticket.token.expose().to_string(),
            has_passcode: false,
        })
        .into_response(),
        Err(e) => {
            // The refusal is what spends the strict budget: a wrong password,
            // a locked room, a removal. A malformed body above is a bug in the
            // client, not an attempt at the password, and does not.
            app.rate.record_join_failure(peer.ip(), &room_id, rate_now);
            join_refusal(e)
        }
    }
}

/// The one refusal that must not tell the client which half it got wrong.
///
/// "There is no such room" and "that password is wrong" are the same answer,
/// with the same status and the same body: otherwise the join form is a room-ID
/// oracle, and an ID is short enough to guess. Every other refusal (locked,
/// removed, full, ended) is a fact about a room the caller is demonstrably at,
/// so it keeps its own message.
fn join_refusal(e: RoomServiceError) -> Response {
    match e {
        RoomServiceError::NoSuchRoom
        | RoomServiceError::PasscodeRequired
        | RoomServiceError::Domain(zoom_domain::room::RoomError::Refused) => json_error(
            StatusCode::FORBIDDEN,
            "no such room, or the room password is wrong",
        ),
        other => room_error(other),
    }
}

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
    if let Err(r) = caller(&app, &room_id, &headers) {
        return *r;
    }
    let Some((state, _roster)) = app.rooms.roster(&room_id) else {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    };
    let Some((deadline, locked, ended_by)) = app.rooms.schedule(&room_id) else {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    };
    let Some(mute_mode) = app.rooms.mute_mode(&room_id) else {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    };
    Json(RoomStateDto {
        state: match state {
            RoomState::Active => "active",
            RoomState::Ended => "ended",
        },
        locked,
        ends_at: deadline
            .and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs()),
        ended_by: ended_by.map(|r| match r {
            EndReason::Host => "host",
            EndReason::Expired => "expired",
            EndReason::Idle => "idle",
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
    if let Err(r) = caller(&app, &room_id, &headers) {
        return *r;
    }
    let Some((state, members)) = app.rooms.roster(&room_id) else {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    };
    if state == RoomState::Ended {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    }
    Json(serde_json::json!({
        "members": members
            .iter()
            .map(|p| roster_entry(p.id.as_str(), &p.name, p.role, p.media, p.host_muted))
            .collect::<Vec<_>>(),
    }))
    .into_response()
}

// -- moderation ---------------------------------------------------------------
//
// Every handler here authenticates (the bearer credential), then delegates. The
// permission decision (host / co-host / guest, and which target each may touch)
// is the domain's; this layer only chooses the HTTP status and the fan-out.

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
    let token = match bearer(&headers) {
        Some(t) => t,
        None => return json_error(StatusCode::UNAUTHORIZED, "no participant credential"),
    };
    match app.rooms.set_locked(&room_id, &token, body.locked) {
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
    participant_id: String,
}

async fn mute_member(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TargetBody>,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    let target = ParticipantId::new(body.participant_id.clone());
    match app.rooms.mute(&room_id, &token, &target) {
        Ok(_) => {
            // Enforcement is two layers, deliberately: the roster message
            // asks the client to mute itself (it switches the control), and
            // the media-plane gate drops the muted publisher's audio on the
            // media thread whether or not the client complied.
            app.media.set_audio_muted(&body.participant_id, true);
            if let Some((_state, roster)) = app.rooms.roster(&room_id)
                && let Some(p) = roster.iter().find(|p| p.id == target)
            {
                app.hub.broadcast_all(
                    &room_id,
                    ServerMsg::MediaState {
                        participant_id: body.participant_id.clone(),
                        mic_muted: p.media.mic_muted,
                        camera_off: p.media.camera_off,
                        host_muted: p.host_muted,
                    },
                );
            }
            Json(serde_json::json!({ "muted": body.participant_id })).into_response()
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
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    let target = ParticipantId::new(body.participant_id.clone());
    match app.rooms.remove(&room_id, &token, &target) {
        Ok(_) => {
            // The room learns they are gone, the removed socket is told why,
            // and dropping its sender closes the channel the WS loop selects
            // on (which ends the socket without re-running `leave`).
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::PeerLeft {
                    participant_id: body.participant_id.clone(),
                },
            );
            app.hub.send_to(
                &room_id,
                &body.participant_id,
                ServerMsg::Removed {
                    room_id: room_id.clone(),
                },
            );
            app.hub.unregister(&room_id, &body.participant_id);
            app.media.drop_label(&body.participant_id);
            Json(serde_json::json!({ "removed": body.participant_id })).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// Host-only. Clear a removal (ADR-0017): the person may join again. Nothing
/// to fan out — the removed member's socket was closed at removal time and
/// no other member's state changes.
async fn allow_back_member(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TargetBody>,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    let target = ParticipantId::new(body.participant_id.clone());
    match app.rooms.allow_back(&room_id, &token, &target) {
        Ok(_) => Json(serde_json::json!({ "allowed_back": body.participant_id })).into_response(),
        Err(e) => room_error(e),
    }
}

async fn transfer_host(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TargetBody>,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    let Some(caller_id) = app.rooms.participant_of(&room_id, &token) else {
        return json_error(StatusCode::FORBIDDEN, "not a member of this room");
    };
    let target = ParticipantId::new(body.participant_id.clone());
    match app.rooms.transfer_host(&room_id, &token, &target) {
        Ok(_) => {
            // Two roles changed. The previous host is known to be the caller.
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::RoleChanged {
                    participant_id: caller_id.as_str().to_string(),
                    role: Role::CoHost.as_str().to_string(),
                },
            );
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::RoleChanged {
                    participant_id: body.participant_id.clone(),
                    role: Role::Host.as_str().to_string(),
                },
            );
            Json(serde_json::json!({ "host": body.participant_id })).into_response()
        }
        Err(e) => room_error(e),
    }
}

#[derive(Deserialize)]
struct CoHostBody {
    participant_id: String,
    co_host: bool,
}

async fn set_co_host(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CoHostBody>,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    let target = ParticipantId::new(body.participant_id.clone());
    match app
        .rooms
        .set_co_host(&room_id, &token, &target, body.co_host)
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
                    participant_id: body.participant_id.clone(),
                    role: role.as_str().to_string(),
                },
            );
            Json(serde_json::json!({
                "participant_id": body.participant_id,
                "role": role.as_str()
            }))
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
    let me = match caller(&app, &room_id, &headers) {
        Ok(id) => id,
        Err(r) => return *r,
    };
    let Some((state, roster)) = app.rooms.roster(&room_id) else {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    };
    if state != RoomState::Active {
        return json_error(StatusCode::FORBIDDEN, "room ended");
    }

    let Ok(offer) = serde_json::from_value::<zoom_media::sfu::SdpOffer>(body.sdp.clone()) else {
        return json_error(StatusCode::BAD_REQUEST, "unparseable SDP offer");
    };
    let label = me.as_str().to_string();
    // str0m serialises SdpAnswer as {type:"answer", sdp} — a valid
    // RTCSessionDescriptionInit, so the browser passes it straight into
    // setRemoteDescription. No wrapper around it.
    match body.kind.as_str() {
        "pub" => match app.media.accept(offer, MediaRole::Pub, label, vec![]).await {
            Ok(answer) => Json(answer).into_response(),
            Err(e) => json_error(StatusCode::BAD_REQUEST, e),
        },
        "sub" => {
            // The server decides what the subscriber receives: every *other*
            // member's stream, in roster order. A client cannot subscribe to
            // a member it should not see.
            let wanted: Vec<String> = roster
                .iter()
                .map(|p| p.id.as_str().to_string())
                .filter(|p| p != me.as_str())
                .collect();
            if wanted.is_empty() {
                return json_error(StatusCode::UNPROCESSABLE_ENTITY, "nobody to subscribe to");
            }
            match app.media.accept(offer, MediaRole::Sub, label, wanted).await {
                Ok(answer) => Json(answer).into_response(),
                Err(e) => json_error(StatusCode::BAD_REQUEST, e),
            }
        }
        other => json_error(
            StatusCode::BAD_REQUEST,
            format!("kind must be pub or sub, got {other:?}"),
        ),
    }
}

/// Diagnostics for the media thread. Authorised by being a real participant
/// somewhere: anonymous mode has no account to check, and the rooms' own
/// members are the only identities that exist.
async fn media_stats(State(app): State<AppShared>, headers: HeaderMap) -> Response {
    let Some(token) = bearer(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if app.rooms.resolve_anywhere(&token).is_none() {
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
    /// The subscriber whose layer is forced.
    participant_id: String,
    /// `q` (low) or `h` (high) — the SFU's rid names.
    to: String,
}

async fn switch_layer(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<SwitchBody>,
) -> Response {
    let me = match caller(&app, &room_id, &headers) {
        Ok(id) => id,
        Err(r) => return *r,
    };
    // Authorisation: only the room's host may force a layer.
    let Some((_state, roster)) = app.rooms.roster(&room_id) else {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    };
    let requester = roster.iter().find(|p| p.id == me);
    let is_host = requester.is_some_and(|p| p.role == Role::Host);
    if !is_host {
        return json_error(StatusCode::FORBIDDEN, "only the host may force a layer");
    }
    if !roster.iter().any(|p| p.id.as_str() == body.participant_id) {
        return json_error(StatusCode::NOT_FOUND, "no such participant");
    }
    let Some(to) = zoom_media::Layer::from_rid(&body.to) else {
        return json_error(StatusCode::BAD_REQUEST, "to must be 'q' or 'h'");
    };
    match app.media.force_layer(&body.participant_id, to).await {
        Ok(changed) => Json(serde_json::json!({ "changed": changed })).into_response(),
        Err(e) => json_error(StatusCode::CONFLICT, e),
    }
}

/// The roster line for one participant (shared with the WS handler).
pub(crate) fn roster_entry(
    participant_id: &str,
    name: &DisplayName,
    role: Role,
    media: MediaState,
    host_muted: bool,
) -> RosterEntry {
    RosterEntry {
        participant_id: participant_id.to_string(),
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
