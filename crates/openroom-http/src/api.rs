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

use openroom_app::auth::AuthError;
use openroom_app::hub::{RosterEntry, ServerMsg};
use openroom_app::rooms::{NewRoom, RoomEvent, RoomServiceError};
use openroom_domain::participant::{ParticipantId, ParticipantToken};
use openroom_domain::room::{
    EndReason, MuteMode, Participant, Role, RoomId, RoomState, SharePolicy as DomainSharePolicy,
};
use openroom_domain::user::{DisplayName, UserId};
use std::net::SocketAddr;

use openroom_media::sfu::Role as MediaRole;

// The REST bodies moved to `openroom-proto` (ADR-0023) so the desktop client parses
// the same structs this handler serialises. Names are unchanged.
use openroom_proto::api::*;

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
        .route("/api/rooms/{room_id}/release", post(release_member))
        .route("/api/rooms/{room_id}/remove", post(remove_member))
        .route("/api/rooms/{room_id}/allow-back", post(allow_back_member))
        .route("/api/rooms/{room_id}/host", post(transfer_host))
        .route("/api/rooms/{room_id}/co-host", post(set_co_host))
        .route("/api/rooms/{room_id}/share", post(start_share))
        .route("/api/rooms/{room_id}/stop-share", post(stop_share))
        .route("/api/rooms/{room_id}/share-policy", post(set_share_policy))
        .route(
            "/api/rooms/{room_id}/breakout",
            get(crate::breakout::breakout_status),
        )
        .route(
            "/api/rooms/{room_id}/breakout/open",
            post(crate::breakout::breakout_open),
        )
        .route(
            "/api/rooms/{room_id}/breakout/move",
            post(crate::breakout::breakout_move),
        )
        .route(
            "/api/rooms/{room_id}/breakout/join",
            post(crate::breakout::breakout_join),
        )
        .route(
            "/api/rooms/{room_id}/breakout/announce",
            post(crate::breakout::breakout_announce),
        )
        .route(
            "/api/rooms/{room_id}/breakout/help",
            post(crate::breakout::breakout_help),
        )
        .route(
            "/api/rooms/{room_id}/breakout/extend",
            post(crate::breakout::breakout_extend),
        )
        .route(
            "/api/rooms/{room_id}/breakout/close",
            post(crate::breakout::breakout_close),
        )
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

async fn mode(State(app): State<AppShared>) -> Json<Mode> {
    Json(Mode {
        auth_mode: app.auth_mode.as_str().to_string(),
        room_id: RoomIdRules {
            min_len: app.room_id_policy.min_len,
            max_len: app.room_id_policy.max_len,
            require_all_classes: app.room_id_policy.require_all_classes,
        },
        display_name_max: 64,
        media_advertise: app.media_advertise.clone(),
        public_base_url: app.public_base_url.clone(),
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

pub(crate) fn json_error(status: StatusCode, msg: impl std::fmt::Display) -> Response {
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
        RoomServiceError::Domain(openroom_domain::room::RoomError::RoomEnded) => StatusCode::GONE,
        RoomServiceError::Domain(openroom_domain::room::RoomError::RoomFull { .. }) => {
            StatusCode::CONFLICT
        }
        // A second presenter while one is live is a conflict with the room's
        // current state, not a permission refusal: the client may retry once the
        // stage is free.
        RoomServiceError::Domain(openroom_domain::room::RoomError::PresenterBusy { .. }) => {
            StatusCode::CONFLICT
        }
        // A moderator naming someone who is not the presenter (or is no longer
        // seated) has a stale target, not a permission problem; the client
        // should drop the roster entry rather than retry with more rights.
        RoomServiceError::Domain(openroom_domain::room::RoomError::NoSuchParticipant) => {
            StatusCode::NOT_FOUND
        }
        RoomServiceError::Domain(_) => StatusCode::FORBIDDEN,
        RoomServiceError::Breakout(e) => match e {
            openroom_domain::breakout::BreakoutError::NotHost
            | openroom_domain::breakout::BreakoutError::NotPermitted => StatusCode::FORBIDDEN,
            openroom_domain::breakout::BreakoutError::HelpCooldown { .. } => {
                StatusCode::TOO_MANY_REQUESTS
            }
            openroom_domain::breakout::BreakoutError::AlreadyOpen
            | openroom_domain::breakout::BreakoutError::NotOpen
            | openroom_domain::breakout::BreakoutError::ParentEnded => StatusCode::CONFLICT,
            openroom_domain::breakout::BreakoutError::NoSuchRoom(_)
            | openroom_domain::breakout::BreakoutError::RoomIndex(_)
            | openroom_domain::breakout::BreakoutError::UnknownParticipant
            | openroom_domain::breakout::BreakoutError::NotSeated => StatusCode::NOT_FOUND,
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        },
        RoomServiceError::BreakoutEntryRequired => StatusCode::FORBIDDEN,
        RoomServiceError::TreeFull { .. } => StatusCode::FORBIDDEN,
    }
}

pub(crate) fn room_error(e: RoomServiceError) -> Response {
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
    session: &openroom_domain::session::Session,
    account: Option<&openroom_domain::user::Account>,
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
            transition: None,
        })
        .into_response(),
        Err(e) => room_error(e),
    }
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
    let ticket = match c.transition_token.as_deref() {
        Some(tt) if !tt.is_empty() => {
            app.rooms
                .issue_breakout(&room_id, name, presented.as_ref(), tt, now)
        }
        _ => app
            .rooms
            .issue(&room_id, name, passcode, presented.as_ref(), now),
    };
    match ticket {
        Ok(ticket) => Json(Issued {
            room_id: room_id.clone(),
            participant_id: ticket.participant_id.as_str().to_string(),
            token: ticket.token.expose().to_string(),
            has_passcode: false,
            transition: ticket.transition,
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
        | RoomServiceError::Domain(openroom_domain::room::RoomError::Refused) => json_error(
            StatusCode::FORBIDDEN,
            "no such room, or the room password is wrong",
        ),
        other => room_error(other),
    }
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
    let Some((share_policy, presenter)) = app.rooms.share_state(&room_id) else {
        return json_error(StatusCode::NOT_FOUND, "no such room");
    };
    Json(RoomStateDto {
        state: match state {
            RoomState::Active => "active",
            RoomState::Ended => "ended",
        }
        .to_string(),
        locked,
        ends_at: deadline
            .and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs()),
        ended_by: ended_by.map(|r| {
            match r {
                EndReason::Host => "host",
                EndReason::Expired => "expired",
                EndReason::Idle => "idle",
            }
            .to_string()
        }),
        mute_mode: mute_mode.as_str().to_string(),
        share_policy: wire_share_policy(share_policy),
        presenter_id: presenter.map(|p| p.as_str().to_string()),
    })
    .into_response()
}

/// Domain share policy → wire enum. `openroom-domain` cannot depend on `openroom-proto`
/// (it is the wire contract's crate), so the leaf mapping lives here where both
/// are in scope.
fn wire_share_policy(policy: DomainSharePolicy) -> SharePolicy {
    match policy {
        DomainSharePolicy::All => SharePolicy::All,
        DomainSharePolicy::HostOnly => SharePolicy::HostOnly,
    }
}

fn domain_share_policy(policy: SharePolicy) -> DomainSharePolicy {
    match policy {
        SharePolicy::All => DomainSharePolicy::All,
        SharePolicy::HostOnly => DomainSharePolicy::HostOnly,
    }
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
        "members": members.iter().map(roster_entry).collect::<Vec<_>>(),
    }))
    .into_response()
}

// -- moderation ---------------------------------------------------------------
//
// Every handler here authenticates (the bearer credential), then delegates. The
// permission decision (host / co-host / guest, and which target each may touch)
// is the domain's; this layer only chooses the HTTP status and the fan-out.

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

/// Release a host mute (ADR-0018). The mirror of [`mute_member`] in *permission*
/// only — the same moderation matrix, the same two enforcement layers — but it
/// does **not** raise the participant's microphone. It clears the host flag; the
/// mic stays down and the answer says so (`mic_muted` still true). Opening the
/// mic is the participant's own action: a forced remote unmute is deliberately
/// not implemented, because no room setting authorises one (the candidate is
/// recorded in `docs/m4-plan.md`).
async fn release_member(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TargetBody>,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    let target = ParticipantId::new(body.participant_id.clone());
    match app.rooms.release(&room_id, &token, &target) {
        Ok(_) => {
            let mut answer = serde_json::json!({ "released": body.participant_id });
            if let Some((_state, roster)) = app.rooms.roster(&room_id)
                && let Some(p) = roster.iter().find(|p| p.id == target)
            {
                // The gate follows the room's mute flag (`mic_muted`), so
                // releasing `host_muted` leaves it closed while the mic flag is
                // down. The participant's own media-state frame opens it.
                app.media
                    .set_audio_muted(&body.participant_id, p.media.mic_muted);
                app.hub.broadcast_all(
                    &room_id,
                    ServerMsg::MediaState {
                        participant_id: body.participant_id.clone(),
                        mic_muted: p.media.mic_muted,
                        camera_off: p.media.camera_off,
                        host_muted: p.host_muted,
                    },
                );
                answer["mic_muted"] = serde_json::json!(p.media.mic_muted);
                answer["host_muted"] = serde_json::json!(p.host_muted);
            }
            Json(answer).into_response()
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
    let _order = app.stage_order.lock().unwrap();
    match app.rooms.remove(&room_id, &token, &target) {
        Ok(event) => {
            // The room learns they are gone, the removed socket is told why,
            // and dropping its sender closes the channel the WS loop selects
            // on (which ends the socket without re-running `leave`).
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::PeerLeft {
                    participant_id: body.participant_id.clone(),
                },
            );
            // The Stage flag rides the removal event, read under the service's
            // own lock: a concurrent start cannot make this decision lie.
            if matches!(
                event,
                RoomEvent::Removed {
                    was_presenter: true,
                    ..
                }
            ) {
                // `remove` cleared the slot; tell the Stage the same way a
                // self-stop would, and revoke the removed presenter's screen
                // authorization at the media plane.
                app.media.set_screen_sharing(&body.participant_id, false);
                app.hub
                    .broadcast_all(&room_id, ServerMsg::PresenterChanged { presenter_id: None });
            }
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
    let target = ParticipantId::new(body.participant_id.clone());
    match app.rooms.transfer_host(&room_id, &token, &target) {
        Ok(_) => {
            // Two roles changed. One snapshot, so no client can observe the
            // half-applied pair (old host still host, new host still guest).
            let Some(roster) = roster_snapshot(&app, &room_id) else {
                return json_error(StatusCode::NOT_FOUND, "no such room");
            };
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::Roster {
                    roster: roster.clone(),
                },
            );
            Json(serde_json::json!({ "roster": roster })).into_response()
        }
        Err(e) => room_error(e),
    }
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
            // The role is in the roster, and the roster is what every client
            // renders; send the snapshot rather than a delta a client has to
            // merge. The response carries the same snapshot, so the actor is
            // never behind its own click.
            let Some(roster) = roster_snapshot(&app, &room_id) else {
                return json_error(StatusCode::NOT_FOUND, "no such room");
            };
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::Roster {
                    roster: roster.clone(),
                },
            );
            Json(serde_json::json!({ "roster": roster })).into_response()
        }
        Err(e) => room_error(e),
    }
}

// -- screen share ----------------------------------------------------

/// Start a screen share. Self-only: a client can only claim the slot for itself,
/// and the permission (policy, one presenter) is the domain's. The capture is
/// the client's; the server records who is sharing and fans the
/// `PresenterChanged` every other client builds its Stage from.
async fn start_share(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    // Hold the stage gate across the mutation and its fan-out: the two take
    // different locks, so without one gate another transition could broadcast
    // an older frame after this one.
    let _order = app.stage_order.lock().unwrap();
    match app.rooms.start_share(&room_id, &token) {
        Ok(RoomEvent::ShareStarted {
            participant,
            changed,
            ..
        }) => {
            let presenter_id = participant.as_str().to_string();
            // Authorize the presenter's screen at the media plane: from here,
            // their screen RTP may leave the SFU. Idempotent, so a retry by the
            // presenter already holding the slot re-asserts the same grant.
            app.media.set_screen_sharing(&presenter_id, true);
            // Only a real transition is news, and the service decides that
            // under its own lock: a presenter retrying their own start keeps
            // the slot without a second, identical stage-change frame.
            if changed {
                app.hub.broadcast_all(
                    &room_id,
                    ServerMsg::PresenterChanged {
                        presenter_id: Some(presenter_id.clone()),
                    },
                );
            }
            Json(serde_json::json!({ "presenter_id": presenter_id })).into_response()
        }
        Ok(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "unexpected room event"),
        Err(e) => room_error(e),
    }
}

/// Stop a share. The presenter names themselves; a moderator names the
/// presenter. Self is always allowed; host any; co-host guests only.
async fn stop_share(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<StopShareBody>,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    let target = ParticipantId::new(body.participant_id.clone());
    let _order = app.stage_order.lock().unwrap();
    match app.rooms.stop_share(&room_id, &token, &target) {
        Ok(_) => {
            // Revoke the stopped presenter's screen authorization at the media
            // plane: no further screen frames leave the SFU for this label.
            app.media.set_screen_sharing(&body.participant_id, false);
            app.hub
                .broadcast_all(&room_id, ServerMsg::PresenterChanged { presenter_id: None });
            Json(serde_json::json!({ "stopped": body.participant_id })).into_response()
        }
        Err(e) => room_error(e),
    }
}

/// Narrow or reopen who may share. Host or co-host only; the domain decides.
async fn set_share_policy(
    State(app): State<AppShared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<SharePolicyBody>,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "no participant credential");
    };
    match app
        .rooms
        .set_share_policy(&room_id, &token, domain_share_policy(body.policy))
    {
        Ok(_) => {
            app.hub.broadcast_all(
                &room_id,
                ServerMsg::SharePolicyChanged {
                    policy: body.policy.as_str().to_string(),
                },
            );
            Json(serde_json::json!({ "share_policy": body.policy })).into_response()
        }
        Err(e) => room_error(e),
    }
}

// -- media -------------------------------------------------------------------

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

    let Ok(offer) = serde_json::from_value::<openroom_media::sfu::SdpOffer>(body.sdp.clone())
    else {
        return json_error(StatusCode::BAD_REQUEST, "unparseable SDP offer");
    };
    // The offer's `m=video` kinds, mapped to the media plane's own copy at this
    // seam (the SFU does not depend on the wire crate). Empty when the client
    // sent none, which the SFU reads as the camera-only shape.
    let video_kinds: Vec<openroom_media::VideoKind> = body
        .video_kinds
        .iter()
        .map(|k| match k {
            openroom_proto::api::VideoKind::Camera => openroom_media::VideoKind::Camera,
            openroom_proto::api::VideoKind::Screen => openroom_media::VideoKind::Screen,
        })
        .collect();
    let label = me.as_str().to_string();
    // str0m serialises SdpAnswer as {type:"answer", sdp} — a valid
    // RTCSessionDescriptionInit, so the browser passes it straight into
    // setRemoteDescription. No wrapper around it.
    match body.kind.as_str() {
        "pub" => {
            // W2-L16: evict any ghost leg this label/role left from a previous
            // session before accepting the fresh offer, so a rejoin or a
            // Tier1/Tier2 re-offer binds cleanly instead of racing the stale
            // route (ghost legs otherwise expire only after 15s/30s).
            app.media.drop_role(&label, MediaRole::Pub);
            match app
                .media
                .accept_kinds(
                    offer,
                    MediaRole::Pub,
                    label.clone(),
                    vec![],
                    video_kinds,
                    &room_id,
                )
                .await
            {
                Ok(answer) => {
                    // Re-sync the fresh publisher leg's gates from the room's
                    // own roster entry for this participant, **re-read after
                    // the accept**: the pre-await snapshot can be stale if a
                    // host mute / release / media_state landed while the accept
                    // was in flight, and its gate job would then be enqueued
                    // after the newer one and wrongly re-open the gate. The
                    // dropped leg above may have carried a stale gate too; a
                    // lasting host mute or camera-off in the current roster
                    // still holds, and a cleared flag no longer mutes the new
                    // leg.
                    if let Some((_, current)) = app.rooms.roster(&room_id)
                        && let Some(p) = current.iter().find(|p| p.id == me)
                    {
                        let (audio_muted, video_disabled) =
                            publisher_gates(p.media.mic_muted, p.host_muted, p.media.camera_off);
                        app.media.set_audio_muted(&label, audio_muted);
                        app.media.set_video_disabled(&label, video_disabled);
                    }
                    Json(answer).into_response()
                }
                Err(e) => json_error(StatusCode::BAD_REQUEST, e),
            }
        }
        "sub" => {
            // The subscriber says which participants it built m-lines for, in
            // order. The server checks that list against the roster and against
            // the offer's own media sections, because the answer's m-lines are
            // matched to it positionally: one entry the server trimmed, or one
            // m-line more than there is an entry for, would put a later
            // participant's stream on the wrong person's tile. Refusing is the
            // only outcome that cannot do that.
            //
            // Without a list (a browser client, or an older one) the server
            // decides: every *other* member, in roster order.
            let admitted: Vec<String> = roster
                .iter()
                .map(|p| p.id.as_str().to_string())
                .filter(|p| p != me.as_str())
                .collect();
            let wanted = match body.wanted {
                None => admitted,
                Some(list) => match checked_wanted(&list, &admitted) {
                    Ok(list) => list,
                    Err(e) => return json_error(StatusCode::BAD_REQUEST, e),
                },
            };
            if wanted.is_empty() {
                return json_error(StatusCode::UNPROCESSABLE_ENTITY, "nobody to subscribe to");
            }
            let (video, audio) = match offered_media(&body.sdp) {
                Some(counts) => counts,
                None => {
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        "the offer has no sdp text to read its media sections from",
                    );
                }
            };
            let expect = wanted.len();
            // One video m-line per participant (camera only) or two (camera then
            // screen). The SFU refuses any other shape and checks the tags; this
            // is the cheap count in front of it.
            if (video != expect && video != 2 * expect) || (audio != 0 && audio != expect) {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "an offer for {expect} participants carries {video} video and {audio} audio \
                         m-lines; expected {expect} or {} video and 0 or {expect} audio",
                        2 * expect
                    ),
                );
            }
            // W2-L16: evict any ghost subscriber leg for this label before
            // accepting (see the pub arm above).
            app.media.drop_role(&label, MediaRole::Sub);
            match app
                .media
                .accept_kinds(offer, MediaRole::Sub, label, wanted, video_kinds, &room_id)
                .await
            {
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

/// The media-plane gates a publisher leg starts with from the roster's own
/// truth: audio is muted while the mic is muted or a host forced it, video is
/// disabled while the camera is reported off. Pure so the flag combinations
/// are testable without a room service.
fn publisher_gates(mic_muted: bool, host_muted: bool, camera_off: bool) -> (bool, bool) {
    (mic_muted || host_muted, camera_off)
}

/// The client's own subscriber list, checked against the room.
///
/// Every entry must be a *present, other* participant and must appear exactly
/// once. The answer carries one video m-line per entry, matched positionally, so
/// a name the server cannot serve has to fail the whole offer: trimming it
/// would silently move every later participant's stream onto the wrong mid.
fn checked_wanted(list: &[String], admitted: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for id in list {
        if !admitted.iter().any(|a| a == id) {
            return Err(format!(
                "{id:?} is not another participant of this room, so it cannot be subscribed to; \
                 re-read the roster and offer again"
            ));
        }
        if out.contains(id) {
            return Err(format!("{id:?} appears twice in the subscriber list"));
        }
        out.push(id.clone());
    }
    Ok(out)
}

/// `m=video` and `m=audio` section counts of an SDP offer.
///
/// str0m serialises an offer as `{"type":"offer","sdp":"…"}`, so the count is
/// taken from the text the client itself will be answered in. Counting sections
/// rather than trusting the client's own claim is what makes the positional
/// mid-to-participant mapping checkable.
fn offered_media(sdp: &serde_json::Value) -> Option<(usize, usize)> {
    let text = sdp.get("sdp")?.as_str()?;
    let video = text.lines().filter(|l| l.starts_with("m=video")).count();
    let audio = text.lines().filter(|l| l.starts_with("m=audio")).count();
    Some((video, audio))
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
    let Some(to) = openroom_media::Layer::from_rid(&body.to) else {
        return json_error(StatusCode::BAD_REQUEST, "to must be 'q' or 'h'");
    };
    match app.media.force_layer(&body.participant_id, to).await {
        Ok(changed) => Json(serde_json::json!({ "changed": changed })).into_response(),
        Err(e) => json_error(StatusCode::CONFLICT, e),
    }
}

/// The roster line for one participant (shared with the WS handler). The
/// participant is passed whole rather than field by field: the presence flags
/// the roster shows (media, host mute, the raised hand, the live
/// active-speaker signal) are all read off the same seat, and a signature that
/// took them apart would be a long list of bools in an order a caller could
/// silently swap.
pub(crate) fn roster_entry(p: &Participant) -> RosterEntry {
    RosterEntry {
        participant_id: p.id.as_str().to_string(),
        name: p.name.as_str().to_string(),
        role: match p.role {
            Role::Host => "host".to_string(),
            Role::CoHost => "cohost".to_string(),
            Role::Guest => "guest".to_string(),
        },
        mic_muted: p.media.mic_muted,
        camera_off: p.media.camera_off,
        host_muted: p.host_muted,
        hand_raised: p.hand_raised,
        speaking: p.speaking,
    }
}

/// The room's roster, as the wire sees it: one snapshot for the WS fan-out
/// and for the moderation responses. `None` only when the room is gone.
fn roster_snapshot(app: &AppShared, room_id: &str) -> Option<Vec<RosterEntry>> {
    let (_state, members) = app.rooms.roster(room_id)?;
    Some(members.iter().map(roster_entry).collect())
}

#[cfg(test)]
mod tests {
    use super::{checked_wanted, mute_mode_of, offered_media, publisher_gates};
    use openroom_domain::room::MuteMode;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_subscriber_list_keeps_its_order_and_may_omit_people() {
        // The client asked for `second` then `first`, and did not ask for
        // `third`: a subset in the client's own order is exactly what the
        // positional answer mapping needs, so it is served as given.
        let admitted = ids(&["first", "second", "third"]);
        let got = checked_wanted(&ids(&["second", "first"]), &admitted).expect("served");
        assert_eq!(got, ids(&["second", "first"]));
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn a_stranger_cannot_be_subscribed_to() {
        // Not in the room at all. Trimming it would shift `p-two` onto the
        // wrong mid, so the whole offer has to fail.
        let admitted = ids(&["p-one", "p-two"]);
        let err = checked_wanted(&ids(&["p-one", "ghost"]), &admitted).expect_err("refused");
        assert!(err.contains("ghost"), "{err}");
    }

    #[test]
    fn the_caller_itself_is_not_a_subscribable_participant() {
        // `admitted` is the roster minus the caller, so offering oneself is the
        // same failure as offering a stranger — and it must be, because a
        // subscriber cannot receive from its own publisher session here.
        let admitted = ids(&["p-one"]);
        let err = checked_wanted(&ids(&["me", "p-one"]), &admitted).expect_err("refused");
        assert!(err.contains("\"me\""), "{err}");
    }

    #[test]
    fn a_name_twice_is_refused() {
        let admitted = ids(&["p-one", "p-two"]);
        let err = checked_wanted(&ids(&["p-one", "p-one"]), &admitted).expect_err("refused");
        assert!(err.contains("twice"), "{err}");
    }

    #[test]
    fn the_offer_media_sections_are_counted_from_the_sdp_text() {
        let offer = serde_json::json!({
            "type": "offer",
            "sdp": "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n",
        });
        assert_eq!(offered_media(&offer), Some((2, 1)));
    }

    #[test]
    fn an_offer_with_no_sdp_text_has_no_countable_sections() {
        // A body misshaped enough to have no `sdp` string is refused rather
        // than treated as zero media, which would pass the `wanted` check.
        assert_eq!(offered_media(&serde_json::json!({ "type": "offer" })), None);
        assert_eq!(offered_media(&serde_json::json!("v=0\r\n")), None);
    }

    #[test]
    fn a_publishers_gates_follow_the_roster_flags() {
        // Eight combinations of mic_muted / host_muted / camera_off: audio is
        // closed when either mute flag is set, video is disabled only when the
        // camera is reported off. A stale gate from the previous leg must not
        // survive a fresh accept (the offer arm re-applies this from roster).
        for mic_muted in [false, true] {
            for host_muted in [false, true] {
                for camera_off in [false, true] {
                    assert_eq!(
                        publisher_gates(mic_muted, host_muted, camera_off),
                        (mic_muted || host_muted, camera_off),
                        "mic={mic_muted} host={host_muted} cam_off={camera_off}"
                    );
                }
            }
        }
        assert_eq!(publisher_gates(false, false, false), (false, false));
        assert_eq!(publisher_gates(true, false, false), (true, false));
        assert_eq!(publisher_gates(false, true, false), (true, false));
        assert_eq!(publisher_gates(false, false, true), (false, true));
    }

    #[test]
    fn a_create_without_mute_mode_makes_an_allow_room() {
        // ADR-0018: the create body carries an optional `mute_mode`, and the
        // absent field (or an explicit empty string) is the product default,
        // allow. `mute_mode_of` is the one decision point the create handler
        // reads, so the default is pinned here rather than re-derived; strict
        // is the opt-in.
        assert_eq!(mute_mode_of(None).ok(), Some(MuteMode::Allow));
        assert_eq!(mute_mode_of(Some("")).ok(), Some(MuteMode::Allow));
        assert_eq!(mute_mode_of(Some("allow")).ok(), Some(MuteMode::Allow));
        assert_eq!(mute_mode_of(Some("strict")).ok(), Some(MuteMode::Strict));
    }
}
