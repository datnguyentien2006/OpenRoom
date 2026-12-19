//! Integration gate: a live openroomd stack (axum + app services + media thread),
//! driven over real HTTP and a real WebSocket.
//!
//! What "passes" here is the signalling path a browser walks, in the shape the
//! product actually has (ADR-0019): create a room with an ID you chose → get a
//! participant token → open the socket with it → roster events. No account is
//! involved in anonymous mode, and the account tests below prove that the
//! accounts mode still works when a deployment asks for it.
//!
//! Media ICE/SDP with a real encoder is the browser gate's job (S2a); here we
//! prove the auth and authorisation decisions around it.

use std::time::{Duration, SystemTime};

use axum::http::header::SET_COOKIE;
use futures_util::{SinkExt, StreamExt};
use openroom_app::auth::{AuthConfig, AuthService, MemoryAccountStore};
use openroom_app::entitle::EntitlementService;
use openroom_app::hub::Hub;
use openroom_app::rooms::RoomService;
use openroom_domain::entitle::{Entitlements, Limits, Plan, PlanId};
use openroom_domain::room::RoomIdPolicy;
use openroom_http::ratelimit::RateLimitConfig;
use openroom_http::{App, AuthMode, clock::Clock};
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

struct TestServer {
    base: String,
    shutdown: tokio::sync::oneshot::Sender<()>,
    mode: AuthMode,
    /// Accounts mode only: the session cookie of the harness' own account.
    /// Creating a room requires a logged-in creator in that mode, so the
    /// helpers can still act as one. `None` in anonymous mode, where there is
    /// no account surface at all.
    session: Option<String>,
}

/// The deployment mode the harness boots when a test does not name one.
///
/// The product is anonymous; the gate (`scripts/gate.ps1`) runs this suite once
/// with `OPENROOM_AUTH_MODE=anonymous` and once with `OPENROOM_AUTH_MODE=accounts`, so the
/// same tests are proved to hold in either deployment. A test that needs a
/// specific mode calls `spawn_with_auth` directly and is unaffected.
fn selected_mode() -> AuthMode {
    match std::env::var("OPENROOM_AUTH_MODE").as_deref() {
        Ok("accounts") => AuthMode::Accounts,
        Ok("anonymous") | Err(_) => AuthMode::Anonymous,
        Ok(other) => panic!("OPENROOM_AUTH_MODE must be anonymous or accounts, got {other:?}"),
    }
}

async fn spawn_server() -> TestServer {
    spawn_with_auth(selected_mode()).await
}

async fn spawn_with_auth(mode: AuthMode) -> TestServer {
    spawn_with(
        mode,
        RateLimitConfig {
            failed_joins_per_room_per_minute: 0,
            join_attempts_per_address_per_minute: 0,
            create_per_minute: 0,
        },
        Clock::system(),
    )
    .await
}

/// A server with the real per-address limits, for the tests that prove the two
/// 429 paths (the strict failed-join budget and the blunter total budget).
///
/// The limiter's clock is pinned to the start of a minute. Its windows are
/// fixed wall-clock minutes, so a test that walks up to a limit and then one
/// past it is otherwise racing the boundary: if the minute rolls over between
/// two requests, the budget is legitimately fresh and the test fails on a
/// correct server. Pinning makes the window a fact rather than a coin flip.
async fn spawn_with_rate(rate: RateLimitConfig) -> TestServer {
    spawn_with(
        AuthMode::Anonymous,
        rate,
        Clock::fixed(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_040)),
    )
    .await
}

async fn spawn_with(mode: AuthMode, rate: RateLimitConfig, rate_clock: Clock) -> TestServer {
    spawn_with_cap(mode, rate, rate_clock, 10, None).await
}

/// The same harness with the plan's participant cap and meeting deadline
/// chosen by the test: the meeting-tree tests seat a whole tree past the
/// default cap, and the breakout clamp test needs a parent with a deadline.
async fn spawn_with_cap(
    mode: AuthMode,
    rate: RateLimitConfig,
    rate_clock: Clock,
    cap: u32,
    meeting_duration: Option<Duration>,
) -> TestServer {
    // Real limits from a constructed table — the test configures them exactly
    // like openroomd does; no service-side defaults exist to lean on.
    let table = Entitlements::new(
        vec![Plan {
            id: PlanId::new("free"),
            limits: Limits {
                max_room_participants: cap,
                max_live_rooms_per_user: 2,
                max_meeting_duration: meeting_duration,
            },
        }],
        PlanId::new("free"),
    )
    .unwrap();
    let entitle = EntitlementService::new(table, Default::default()).unwrap();
    let auth_cfg = AuthConfig {
        session_ttl: Duration::from_secs(3600),
        password_min_len: 8,
        password_max_len: 128,
        user_id_min_len: 3,
        user_id_max_len: 32,
    };

    let web_dir = test_web_dir();

    // Port 0: the OS assigns the media socket; no test collisions.
    let media = openroom_media::spawn(
        "127.0.0.1:0".parse().unwrap(),
        0,
        openroom_media::Config::default(),
    )
    .unwrap();

    let app = App {
        auth: AuthService::new(MemoryAccountStore::new(), auth_cfg).into(),
        entitle: entitle.into(),
        rooms: RoomService::new().into(),
        hub: Hub::new(),
        stage_order: std::sync::Mutex::new(()),
        media,
        web_dir,
        media_advertise: vec!["127.0.0.1:0".into()],
        public_base_url: None,
        auth_mode: mode,
        room_id_policy: RoomIdPolicy::default(),
        // The default harness is unlimited on purpose: this suite makes dozens
        // of joins from 127.0.0.1 in a few milliseconds, which a realistic
        // per-address window would refuse mid-test. The limiter itself is
        // unit-tested in `ratelimit.rs`, and `spawn_with_rate` is used by the
        // one test that proves the 429 path.
        rate: openroom_http::ratelimit::RateLimiter::new(rate),
        rate_clock,
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let server = axum::serve(
            listener,
            openroom_http::api::router(std::sync::Arc::new(app))
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = rx.await;
        });
        let _ = server.await;
    });

    let base = format!("http://{addr}");
    let session = if mode == AuthMode::Accounts {
        Some(harness_session(&base).await)
    } else {
        None
    };

    TestServer {
        base,
        shutdown: tx,
        mode,
        session,
    }
}

/// Register the harness' own account and hand back its session cookie.
///
/// Accounts mode gates room *creation* on a logged-in account (its plan fixes
/// the cap and the live-room quota). The harness needs such an account so the
/// same tests can run in either deployment mode.
async fn harness_session(base: &str) -> String {
    let res = client()
        .post(format!("{base}/api/register"))
        .json(
            &json!({ "user_id": "harness", "password": "harness-pass", "display_name": "harness" }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        200,
        "the harness account must register in accounts mode"
    );
    res.headers()
        .get(SET_COOKIE)
        .expect("register sets a session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

/// What the server hands a participant: everything needed to act as them.
#[derive(Clone, Debug)]
struct Credential {
    participant_id: String,
    token: String,
}

impl Credential {
    /// The `Authorization` header value for this credential.
    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

/// The SPA shell, written **once** per test binary.
///
/// Every server in this file serves the same directory, and the tests run in
/// parallel. Rewriting `index.html` on each spawn meant a `fs::write` (which
/// truncates first) could be observed mid-write by another test's request —
/// a 200 with an empty body, which is exactly what the fallback assertion
/// checks. One write, before any server exists, removes the race.
fn test_web_dir() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join("openroom-http-test-web");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html><title>t</title>").unwrap();
        dir
    })
    .clone()
}

/// POST `/api/rooms` the way a browser would: with the account's session cookie
/// in accounts mode, and without one in anonymous mode, where there is no
/// account surface to have a cookie from.
async fn create_http(server: &TestServer, body: serde_json::Value) -> reqwest::Response {
    let mut req = client()
        .post(format!("{}/api/rooms", server.base))
        .json(&body);
    if server.mode == AuthMode::Accounts {
        req = req.header("cookie", server.session.as_deref().unwrap_or_default());
    }
    req.send().await.unwrap()
}

/// Create a room with the ID the host chose.
async fn create_room(
    server: &TestServer,
    room_id: &str,
    name: &str,
    passcode: &str,
    mute_mode: Option<&str>,
) -> Credential {
    let mut body = json!({
        "room_id": room_id,
        "display_name": name,
        "passcode": passcode,
    });
    if let Some(m) = mute_mode {
        body["mute_mode"] = json!(m);
    }
    let res = create_http(server, body).await;
    assert_eq!(res.status(), 200, "create: {}", res.status());
    let v: serde_json::Value = res.json().await.unwrap();
    Credential {
        participant_id: v["participant_id"].as_str().unwrap().to_string(),
        token: v["token"].as_str().unwrap().to_string(),
    }
}

/// Join over HTTP: the credential the client will present to the socket.
async fn join_room(
    base: &str,
    room_id: &str,
    name: &str,
    passcode: &str,
    presented: Option<&str>,
) -> Credential {
    let mut body = json!({ "display_name": name, "passcode": passcode });
    if let Some(t) = presented {
        body["token"] = json!(t);
    }
    let res = client()
        .post(format!("{base}/api/rooms/{room_id}/join"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "join: {}", res.status());
    let v: serde_json::Value = res.json().await.unwrap();
    Credential {
        participant_id: v["participant_id"].as_str().unwrap().to_string(),
        token: v["token"].as_str().unwrap().to_string(),
    }
}

#[tokio::test]
async fn a_room_is_created_joined_and_walked_over_http_and_ws() {
    let server = spawn_server().await;
    let base = &server.base;

    // The harness booted whichever deployment mode the gate named. Proving it
    // from the server's own answer is what makes the two gate runs different
    // rather than the same run twice.
    let mode: serde_json::Value = client()
        .get(format!("{base}/api/mode"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        mode["auth_mode"],
        server.mode.as_str(),
        "OPENROOM_AUTH_MODE must be the deployment mode this harness boots"
    );
    // The host typed the ID; the server stores exactly it and hands back a
    // credential. Nothing about an account.
    let host = create_room(&server, "team4", "hostuser", "", None).await;
    assert!(!host.token.is_empty());

    // A second person joins by ID alone (no passcode on this room).
    let bob = join_room(base, "team4", "bob", "", None).await;
    assert_ne!(bob.participant_id, host.participant_id);

    // Bob's socket, with his token as the subprotocol. The first frame is the
    // Joined ack, and the role is the room's, not his claim.
    let ws_url = format!("{}/api/rooms/team4/ws", base.replace("http", "ws"));
    let mut host_ws = connect_ws(&ws_url, &host.token).await.unwrap();
    let joined = next_json(&mut host_ws).await;
    assert_eq!(joined["you"]["role"], "host", "the creator's credential");

    let mut bob_ws = connect_ws(&ws_url, &bob.token).await.unwrap();
    let joined = next_json(&mut bob_ws).await;
    assert_eq!(joined["type"], "joined");
    assert_eq!(joined["you"]["participant_id"], bob.participant_id);
    assert_eq!(joined["you"]["role"], "guest");
    assert_eq!(joined["roster"].as_array().unwrap().len(), 2);

    // The host learns about the guest's arrival.
    let frame = next_of_type(&mut host_ws, "peer_joined").await;
    assert_eq!(frame["entry"]["participant_id"], bob.participant_id);

    // The roster endpoint answers the member and refuses everyone else.
    let roster: serde_json::Value = client()
        .get(format!("{base}/api/rooms/team4/roster"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(roster["members"].as_array().unwrap().len(), 2);

    // No credential at all → 401; a token that is not seated here → 403.
    let anon = client()
        .get(format!("{base}/api/rooms/team4/roster"))
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), 401);
    let stranger = join_room(base, "team4", "stranger", "", None).await;
    let other = create_room(&server, "elsewhere", "someone", "", None).await;
    let refused = client()
        .get(format!("{base}/api/rooms/team4/roster"))
        .header("authorization", other.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.status(),
        403,
        "a member of another room is not a member here"
    );
    let _ = stranger;

    // The media thread's stats endpoint is participant-authenticated.
    let stats = client()
        .get(format!("{base}/api/media/stats"))
        .send()
        .await
        .unwrap();
    assert_eq!(stats.status(), 401);
    let stats = client()
        .get(format!("{base}/api/media/stats"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(stats.status(), 200);

    // Non-member SDP attempt → 403 (membership is the media authorisation).
    let offer = client()
        .post(format!("{base}/api/rooms/team4/offer"))
        .header("authorization", other.auth())
        .json(&json!({ "kind": "pub", "sdp": { "type": "offer", "sdp": "v=0\r\n" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(offer.status(), 403);

    // Unknown path falls back to the shell (SPA refresh behaviour).
    let shell = client()
        .get(format!("{base}/some/deep/link"))
        .send()
        .await
        .unwrap();
    assert_eq!(shell.status(), 200);
    assert!(shell.text().await.unwrap().contains("<title>"));

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn the_room_id_policy_is_enforced_at_creation() {
    let server = spawn_server().await;
    let base = &server.base;

    // A taken ID is refused, and the room behind it keeps its people.
    let host = create_room(&server, "standup", "host", "", None).await;
    let guest = join_room(base, "standup", "guest", "", None).await;
    let mut guest_ws = connect_ws(
        &format!("{}/api/rooms/standup/ws", base.replace("http", "ws")),
        &guest.token,
    )
    .await
    .unwrap();
    let _ = next_json(&mut guest_ws).await;

    let taken = create_http(
        &server,
        json!({ "room_id": "standup", "display_name": "impostor" }),
    )
    .await;
    assert_eq!(
        taken.status(),
        409,
        "a taken ID is a conflict, not a takeover"
    );
    let roster: serde_json::Value = client()
        .get(format!("{base}/api/rooms/standup/roster"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(roster["members"].as_array().unwrap().len(), 2);

    // The policy: too short, whitespace, a bidi override. Each is named.
    for (bad, why) in [
        ("ab", "shorter than the 4-character minimum"),
        ("two words", "whitespace"),
        ("bidi\u{202E}room", "a right-to-left override"),
    ] {
        let res = create_http(&server, json!({ "room_id": bad, "display_name": "x" })).await;
        assert_eq!(res.status(), 422, "{bad:?} ({why}) must be refused");
        let body: serde_json::Value = res.json().await.unwrap();
        assert!(
            body["error"].as_str().unwrap().contains("room ID"),
            "the refusal must name the input: {body}"
        );
    }

    // A name-free create is refused too, and says why.
    let nameless = create_http(
        &server,
        json!({ "room_id": "anon-room", "display_name": "" }),
    )
    .await;
    assert_eq!(nameless.status(), 422);

    server.shutdown.send(()).unwrap();
}

/// Names are identity too: the stored form is NFC and counted in grapheme
/// clusters, so the same name typed decomposed is the same name, and an
/// invisible bidi override or format character is refused exactly as a room ID
/// that carries one is.
#[tokio::test]
async fn display_names_are_composed_and_invisible_formatting_is_refused() {
    let server = spawn_server().await;
    let base = &server.base;
    let decomposed = "Nguye\u{302}\u{303}n";
    let host = create_room(&server, "vietnamese", decomposed, "", None).await;

    let roster: serde_json::Value = client()
        .get(format!("{base}/api/rooms/vietnamese/roster"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        roster["members"][0]["name"], "Nguyễn",
        "the stored name is NFC, and the roster is what every client sees"
    );

    for (bad, why) in [
        ("a\u{202E}b", "a right-to-left override"),
        ("a\u{200B}b", "a zero width space"),
        ("a\nb", "a control character"),
    ] {
        let res = create_http(
            &server,
            json!({ "room_id": "bad-name", "display_name": bad }),
        )
        .await;
        assert_eq!(res.status(), 422, "{bad:?} ({why}) must be refused");
        let body: serde_json::Value = res.json().await.unwrap();
        assert!(
            body["error"].as_str().unwrap().contains("display name"),
            "the refusal must name the input: {body}"
        );
    }

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn moderation_is_enforced_over_http_and_fans_out() {
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "mods", "hostuser", "", Some("strict")).await;
    let ws_url = format!("{}/api/rooms/mods/ws", base.replace("http", "ws"));

    let mut host_ws = connect_ws(&ws_url, &host.token).await.unwrap();
    let joined = next_json(&mut host_ws).await;
    assert_eq!(joined["you"]["role"], "host");
    // This room is the strict rule's proof; the test below covers the
    // default (allow).
    assert_eq!(joined["mute_mode"], "strict");

    let guest = join_room(base, "mods", "guestuser", "", None).await;
    let mut guest_ws = connect_ws(&ws_url, &guest.token).await.unwrap();
    assert_eq!(next_json(&mut guest_ws).await["you"]["role"], "guest");
    // The host learns about the guest. The join handshake is Joined then
    // ChatHistory, so drain to the frame this step is about rather than
    // assuming it is the very next one.
    next_of_type(&mut host_ws, "peer_joined").await;

    // A guest may not lock the room, and the refusal names the rule.
    let denied = client()
        .post(format!("{base}/api/rooms/mods/lock"))
        .header("authorization", guest.auth())
        .json(&json!({ "locked": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let body: serde_json::Value = denied.json().await.unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("not permitted: lock"),
        "unexpected refusal: {body}"
    );

    // The host may; the room hears it.
    let locked = client()
        .post(format!("{base}/api/rooms/mods/lock"))
        .header("authorization", host.auth())
        .json(&json!({ "locked": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(locked.status(), 200);
    let frame = next_of_type(&mut guest_ws, "room_locked").await;
    assert_eq!(frame["locked"], true);

    // A newcomer cannot join a locked room: the HTTP join is refused before
    // there is anything to connect with.
    let late = client()
        .post(format!("{base}/api/rooms/mods/join"))
        .json(&json!({ "display_name": "latenew" }))
        .send()
        .await
        .unwrap();
    assert_eq!(late.status(), 403);
    assert!(
        late.json::<serde_json::Value>().await.unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("locked")
    );

    // Mute: the guest's own client is told, with the roster's real state.
    let muted = client()
        .post(format!("{base}/api/rooms/mods/mute"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(muted.status(), 200);
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(frame["participant_id"], guest.participant_id);
    assert_eq!(frame["mic_muted"], true);
    assert_eq!(frame["host_muted"], true, "a host mute, not a self-mute");

    // The muted guest's own client cannot talk the room out of it: it claims
    // its mic is open, and every window hears the enforced truth, not the
    // claim (the claim is what a stale local state send would look like).
    guest_ws
        .send(Message::text(
            json!({ "type": "media_state", "mic_muted": false, "camera_off": false }).to_string(),
        ))
        .await
        .unwrap();
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(frame["participant_id"], guest.participant_id);
    assert_eq!(
        frame["mic_muted"], true,
        "the fan-out must carry the stored state, not the muted guest's claim"
    );
    assert_eq!(
        frame["host_muted"], true,
        "the claim did not clear the host's flag either"
    );
    // The host's queue holds the mute POST's frame, then the corrected echo;
    // both say muted.
    let frame = next_of_type(&mut host_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], true);
    let frame = next_of_type(&mut host_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], true);

    // Host transfer: the old host becomes a co-host and loses host-only power.
    let transferred = client()
        .post(format!("{base}/api/rooms/mods/host"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(transferred.status(), 200);
    // One snapshot, not two deltas: neither window can see the transfer
    // half-applied, and the frame is idempotent if it is ever repeated.
    for ws in [&mut host_ws, &mut guest_ws] {
        let frame = next_of_type(ws, "roster").await;
        assert_eq!(role_in(&frame, "hostuser"), "cohost");
        assert_eq!(role_in(&frame, "guestuser"), "host");
    }

    // The new host may appoint a co-host; the demoted old host may not.
    let appointed = client()
        .post(format!("{base}/api/rooms/mods/co-host"))
        .header("authorization", guest.auth())
        .json(&json!({ "participant_id": host.participant_id, "co_host": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(appointed.status(), 200);
    // Every connected window's next roster says co-host, and the actor's own
    // response carries that same snapshot (it must not wait for the fan-out
    // to catch up with its own click).
    let answer: serde_json::Value = appointed.json().await.unwrap();
    assert_eq!(role_in(&answer, "hostuser"), "cohost", "the actor's answer");
    for ws in [&mut guest_ws, &mut host_ws] {
        let frame = next_of_type(ws, "roster").await;
        assert_eq!(role_in(&frame, "hostuser"), "cohost");
    }
    let denied = client()
        .post(format!("{base}/api/rooms/mods/co-host"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest.participant_id, "co_host": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403, "a co-host cannot appoint co-hosts");

    // Removal: the old host is told, and their socket closes.
    let removed = client()
        .post(format!("{base}/api/rooms/mods/remove"))
        .header("authorization", guest.auth())
        .json(&json!({ "participant_id": host.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 200);
    let frame = next_of_type(&mut host_ws, "removed").await;
    assert_eq!(frame["room_id"], "mods");
    let closed = tokio::time::timeout(Duration::from_secs(5), host_ws.next()).await;
    assert!(
        matches!(
            closed,
            // Clean close, or the connection torn down under the removed
            // client. Either way the removed member is no longer connected.
            Ok(None) | Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_)))
        ),
        "the removed member's socket must be closed, got {closed:?}"
    );

    // Room state is member-only: the removed ex-host now gets 403.
    let state = client()
        .get(format!("{base}/api/rooms/mods/state"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(state.status(), 403);

    // ADR-0017, HTTP half: the removal holds against a rejoin, and the
    // refusal names the reason rather than the generic one.
    let refused = client()
        .post(format!("{base}/api/rooms/mods/join"))
        .json(&json!({ "display_name": "hostuser", "token": host.token }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.status(),
        403,
        "the HTTP join path must refuse a removed member"
    );
    let body: serde_json::Value = refused.json().await.unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("removed"),
        "the refusal must name the reason, not the generic refusal: {body}"
    );

    // ADR-0017, socket half: the same credential cannot attach either.
    let refused = connect_ws(&ws_url, &host.token).await;
    let Err(tokio_tungstenite::tungstenite::Error::Http(res)) = refused else {
        panic!("a removed member must be refused at the HTTP upgrade");
    };
    assert_eq!(
        res.status(),
        reqwest::StatusCode::FORBIDDEN,
        "the socket path must refuse a removed member"
    );
    let body = res
        .body()
        .as_ref()
        .map(|b| String::from_utf8_lossy(b).to_string())
        .unwrap_or_default();
    assert!(
        body.to_lowercase().contains("removed"),
        "the socket refusal must name the reason: {body}"
    );

    // The removal is per-credential: a newcomer is unaffected. (Unlock first —
    // the lock from earlier would refuse them for the other reason.)
    let unlocked = client()
        .post(format!("{base}/api/rooms/mods/lock"))
        .header("authorization", guest.auth())
        .json(&json!({ "locked": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(unlocked.status(), 200);
    let newcomer = join_room(base, "mods", "newcomer", "", None).await;
    let mut newcomer_ws = connect_ws(&ws_url, &newcomer.token).await.unwrap();
    assert_eq!(next_json(&mut newcomer_ws).await["you"]["role"], "guest");

    // Only the host's explicit allow-back clears it — and the person rejoins
    // as a fresh guest seat (the old co-host appointment ended with the
    // removal).
    let allowed = client()
        .post(format!("{base}/api/rooms/mods/allow-back"))
        .header("authorization", guest.auth())
        .json(&json!({ "participant_id": host.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), 200);
    let back = join_room(base, "mods", "hostuser", "", Some(&host.token)).await;
    assert_ne!(back.participant_id, host.participant_id, "a fresh seat");
    let mut ex_host = connect_ws(&ws_url, &back.token).await.unwrap();
    let joined = next_json(&mut ex_host).await;
    assert_eq!(
        joined["you"]["role"], "guest",
        "a fresh seat after allow-back, not the host key"
    );

    // The lock is a separate fact and still holds; restore it for the final
    // read so the persisted-shape assertions stay as they were.
    let relocked = client()
        .post(format!("{base}/api/rooms/mods/lock"))
        .header("authorization", guest.auth())
        .json(&json!({ "locked": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(relocked.status(), 200);

    let state: serde_json::Value = client()
        .get(format!("{base}/api/rooms/mods/state"))
        .header("authorization", guest.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["state"], "active");
    assert_eq!(state["locked"], true);
    assert_eq!(state["mute_mode"], "strict");

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn screen_share_is_enforced_over_http_and_fans_out() {
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "sharing", "hostuser", "", None).await;
    let ws_url = format!("{}/api/rooms/sharing/ws", base.replace("http", "ws"));

    let mut host_ws = connect_ws(&ws_url, &host.token).await.unwrap();
    let joined = next_json(&mut host_ws).await;
    assert_eq!(joined["you"]["role"], "host");
    // The default policy ships as `all`, and nothing is presenting yet.
    assert_eq!(joined["share_policy"], "all");
    assert!(joined.get("presenter_id").is_none() || joined["presenter_id"].is_null());

    let guest = join_room(base, "sharing", "guestuser", "", None).await;
    let mut guest_ws = connect_ws(&ws_url, &guest.token).await.unwrap();
    assert_eq!(next_json(&mut guest_ws).await["you"]["role"], "guest");
    assert_eq!(
        next_of_type(&mut host_ws, "peer_joined").await["type"],
        "peer_joined"
    );

    // A guest may start in the default room; the host hears the presenter
    // change, and the authenticated state endpoint names them.
    let started = client()
        .post(format!("{base}/api/rooms/sharing/share"))
        .header("authorization", guest.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(started.status(), 200);
    let frame = next_of_type(&mut host_ws, "presenter_changed").await;
    assert_eq!(frame["presenter_id"], guest.participant_id);

    let state: serde_json::Value = client()
        .get(format!("{base}/api/rooms/sharing/state"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["share_policy"], "all");
    assert_eq!(state["presenter_id"], guest.participant_id);

    // A second presenter is refused as a conflict, naming the holder.
    let busy = client()
        .post(format!("{base}/api/rooms/sharing/share"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(busy.status(), 409, "a live stage is a conflict");
    let body: serde_json::Value = busy.json().await.unwrap();
    assert!(
        body["error"].as_str().unwrap().contains("guestuser"),
        "the refusal should name the presenter: {body}"
    );

    // A retried start from the presenter is idempotent: 200, the same id, and
    // **no** second `presenter_changed` — the next one the host sees is the stop
    // below (a duplicate Some would be drained first and fail that assertion).
    let retried = client()
        .post(format!("{base}/api/rooms/sharing/share"))
        .header("authorization", guest.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(retried.status(), 200);
    let retried_body: serde_json::Value = retried.json().await.unwrap();
    assert_eq!(retried_body["presenter_id"], guest.participant_id);

    // The host narrows the room; every client hears the new policy.
    let narrowed = client()
        .post(format!("{base}/api/rooms/sharing/share-policy"))
        .header("authorization", host.auth())
        .json(&json!({ "policy": "host_only" }))
        .send()
        .await
        .unwrap();
    assert_eq!(narrowed.status(), 200);
    let frame = next_of_type(&mut guest_ws, "share_policy_changed").await;
    assert_eq!(frame["policy"], "host_only");

    // The guest may stop their own share; the stage clears everywhere.
    let stopped = client()
        .post(format!("{base}/api/rooms/sharing/stop-share"))
        .header("authorization", guest.auth())
        .json(&json!({ "participant_id": guest.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 200);
    let frame = next_of_type(&mut host_ws, "presenter_changed").await;
    assert!(
        frame.get("presenter_id").is_none() || frame["presenter_id"].is_null(),
        "the stage must clear: {frame}"
    );

    // With the room narrowed, the guest's share control is refused.
    let blocked = client()
        .post(format!("{base}/api/rooms/sharing/share"))
        .header("authorization", guest.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 403);
    assert!(
        blocked.json::<serde_json::Value>().await.unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("not permitted: share screen")
    );

    // A stop that names someone other than the presenter is a stale target
    // (404), not a permission refusal: start a share, then name a bogus id.
    let host_started = client()
        .post(format!("{base}/api/rooms/sharing/share"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(
        host_started.status(),
        200,
        "the host may share under host_only"
    );
    let _ = next_of_type(&mut host_ws, "presenter_changed").await;

    let stale = client()
        .post(format!("{base}/api/rooms/sharing/stop-share"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": "p-nobody" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        stale.status(),
        404,
        "a non-presenter target is a stale roster entry"
    );

    // A stop with no share at all is the same 404: there is no presenter to
    // name, so it is a stale target rather than a permission refusal.
    let stopped_host = client()
        .post(format!("{base}/api/rooms/sharing/stop-share"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": host.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped_host.status(), 200);
    let _ = next_of_type(&mut host_ws, "presenter_changed").await;

    let nothing = client()
        .post(format!("{base}/api/rooms/sharing/stop-share"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": host.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(nothing.status(), 404, "nobody is presenting");

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn a_departing_presenter_clears_the_stage_for_the_room() {
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "leaving", "hostuser", "", None).await;
    let ws_url = format!("{}/api/rooms/leaving/ws", base.replace("http", "ws"));

    let mut host_ws = connect_ws(&ws_url, &host.token).await.unwrap();
    next_json(&mut host_ws).await; // joined

    let guest = join_room(base, "leaving", "guestuser", "", None).await;
    let mut guest_ws = connect_ws(&ws_url, &guest.token).await.unwrap();
    next_json(&mut guest_ws).await; // joined
    next_of_type(&mut host_ws, "peer_joined").await;

    // The guest presents, then drops their socket. The server's leave path must
    // clear the stage for everyone still in the room.
    client()
        .post(format!("{base}/api/rooms/leaving/share"))
        .header("authorization", guest.auth())
        .send()
        .await
        .unwrap();
    assert_eq!(
        next_of_type(&mut host_ws, "presenter_changed").await["presenter_id"],
        guest.participant_id
    );

    drop(guest_ws);
    let frame = next_of_type(&mut host_ws, "presenter_changed").await;
    assert!(
        frame.get("presenter_id").is_none() || frame["presenter_id"].is_null(),
        "a departing presenter must clear the stage: {frame}"
    );

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn removing_the_presenter_clears_the_stage_but_removing_a_guest_does_not() {
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "staging", "hostuser", "", None).await;
    let ws_url = format!("{}/api/rooms/staging/ws", base.replace("http", "ws"));

    let mut host_ws = connect_ws(&ws_url, &host.token).await.unwrap();
    next_json(&mut host_ws).await; // joined

    let guest1 = join_room(base, "staging", "guestone", "", None).await;
    let mut guest1_ws = connect_ws(&ws_url, &guest1.token).await.unwrap();
    next_json(&mut guest1_ws).await; // joined
    next_of_type(&mut host_ws, "peer_joined").await;

    let guest2 = join_room(base, "staging", "guesttwo", "", None).await;
    let mut guest2_ws = connect_ws(&ws_url, &guest2.token).await.unwrap();
    next_json(&mut guest2_ws).await; // joined
    next_of_type(&mut host_ws, "peer_joined").await;

    // Control: removing a non-presenter must not send `presenter_changed`.
    let removed = client()
        .post(format!("{base}/api/rooms/staging/remove"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest2.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 200);
    client()
        .post(format!("{base}/api/rooms/staging/share"))
        .header("authorization", guest1.auth())
        .send()
        .await
        .unwrap();
    // The first stage event the host sees must be this `Some`, never a spurious
    // `None` from guest2's removal.
    assert_eq!(
        next_of_type(&mut host_ws, "presenter_changed").await["presenter_id"],
        guest1.participant_id,
        "removing a non-presenter must not clear the stage"
    );

    // Removing the presenter clears it.
    let removed = client()
        .post(format!("{base}/api/rooms/staging/remove"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest1.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 200);
    let frame = next_of_type(&mut host_ws, "presenter_changed").await;
    assert!(
        frame.get("presenter_id").is_none() || frame["presenter_id"].is_null(),
        "removing the presenter must clear the stage: {frame}"
    );

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn an_allow_mode_room_lets_the_guest_take_their_mic_back() {
    // ADR-0018: the mode is chosen at creation and changes only what the
    // participant's own unmute means. The host's action is the same in both
    // modes; the escape is what differs.
    let server = spawn_server().await;
    let base = &server.base;

    // An unknown mode is refused rather than silently treated as the default.
    let bad = create_http(
        &server,
        json!({ "room_id": "bad-mode", "display_name": "h", "mute_mode": "sometimes" }),
    )
    .await;
    assert_eq!(bad.status(), 400);
    assert!(
        bad.json::<serde_json::Value>().await.unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("mute_mode")
    );

    // No mute_mode: allow is the default (ADR-0018), which is the point of
    // this test.
    let host = create_room(&server, "chill", "hostuser", "", None).await;
    let ws_url = format!("{}/api/rooms/chill/ws", base.replace("http", "ws"));

    let mut host_ws = connect_ws(&ws_url, &host.token).await.unwrap();
    assert_eq!(
        next_json(&mut host_ws).await["mute_mode"],
        "allow",
        "an absent mute_mode must be the product default (allow)"
    );

    let guest = join_room(base, "chill", "guestuser", "", None).await;
    let mut guest_ws = connect_ws(&ws_url, &guest.token).await.unwrap();
    let joined = next_json(&mut guest_ws).await;
    assert_eq!(joined["you"]["role"], "guest");
    assert_eq!(joined["you"]["host_muted"], false);
    let _ = next_json(&mut host_ws).await; // peer_joined

    // The host mutes: the room reports down and marks it forced.
    let muted = client()
        .post(format!("{base}/api/rooms/chill/mute"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(muted.status(), 200);
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], true);
    assert_eq!(frame["host_muted"], true);
    let frame = next_of_type(&mut host_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], true);

    // The guest takes it back. The server accepts, clears the flag, and every
    // window hears the room's truth — including the release of the SFU gate
    // (which follows host_muted).
    guest_ws
        .send(Message::text(
            json!({ "type": "media_state", "mic_muted": false, "camera_off": false }).to_string(),
        ))
        .await
        .unwrap();
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], false, "allow mode accepts the unmute");
    assert_eq!(frame["host_muted"], false, "and the host's flag is gone");
    let frame = next_of_type(&mut host_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], false);
    assert_eq!(frame["host_muted"], false);

    // The policy is a property of the room, visible to any member.
    let state: serde_json::Value = client()
        .get(format!("{base}/api/rooms/chill/state"))
        .header("authorization", guest.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["mute_mode"], "allow");

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn a_strict_room_and_the_host_release_route_let_the_guest_speak_again() {
    // ADR-0018 names two ways out of a strict host mute: leave, or the host
    // releases it. The release is a real route (`POST /release`) precisely so a
    // strict room is not a dead end. This is that route's server-side proof:
    // the guest's own open-mic claim cannot clear a strict mute, the host's
    // release hands the mic's *control* back without opening it (a host action
    // must not start the far end hearing someone — ADR-0018's consent rule),
    // the guest's own unmute is then what speaks, and the route keeps `mute`'s
    // permission matrix (a guest may not release anyone).
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "sealed", "hostuser", "", Some("strict")).await;
    let ws_url = format!("{}/api/rooms/sealed/ws", base.replace("http", "ws"));

    let mut host_ws = connect_ws(&ws_url, &host.token).await.unwrap();
    assert_eq!(next_json(&mut host_ws).await["mute_mode"], "strict");

    let guest = join_room(base, "sealed", "guestuser", "", None).await;
    let mut guest_ws = connect_ws(&ws_url, &guest.token).await.unwrap();
    assert_eq!(next_json(&mut guest_ws).await["you"]["host_muted"], false);
    let _ = next_json(&mut host_ws).await; // peer_joined

    // The host mutes: down, and marked the host's.
    let muted = client()
        .post(format!("{base}/api/rooms/sealed/mute"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(muted.status(), 200);
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], true);
    assert_eq!(frame["host_muted"], true);
    let _ = next_of_type(&mut host_ws, "media_state").await;

    // Strict: the guest's own open-mic claim does not clear it.
    guest_ws
        .send(Message::text(
            json!({ "type": "media_state", "mic_muted": false, "camera_off": false }).to_string(),
        ))
        .await
        .unwrap();
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(
        frame["host_muted"], true,
        "strict holds the host mute against a self-unmute"
    );
    assert_eq!(frame["mic_muted"], true);
    let _ = next_of_type(&mut host_ws, "media_state").await;

    // The host releases it. The host's rule is gone, but the mic stays down and
    // the answer says so: the release hands the control back, it does not switch
    // the microphone on (a host may silence someone, never speak for them).
    // Opening it is the guest's own act, below.
    let released = client()
        .post(format!("{base}/api/rooms/sealed/release"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(released.status(), 200);
    let body: serde_json::Value = released.json().await.unwrap();
    assert_eq!(body["host_muted"], false, "the host's rule lifted");
    assert_eq!(body["mic_muted"], true, "but the microphone stayed down");
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(
        frame["host_muted"], false,
        "the release cleared the host's rule"
    );
    assert_eq!(frame["mic_muted"], true, "and left the mic down");
    let frame = next_of_type(&mut host_ws, "media_state").await;
    assert_eq!(frame["host_muted"], false);
    assert_eq!(frame["mic_muted"], true);

    // Now the guest's own unmute is theirs again, and the room accepts it: the
    // release is exactly what stopped strict holding the mic down.
    guest_ws
        .send(Message::text(
            json!({ "type": "media_state", "mic_muted": false, "camera_off": false }).to_string(),
        ))
        .await
        .unwrap();
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], false, "the guest's own unmute speaks");
    assert_eq!(frame["host_muted"], false);
    let frame = next_of_type(&mut host_ws, "media_state").await;
    assert_eq!(frame["mic_muted"], false);
    assert_eq!(frame["host_muted"], false);

    // A guest may not release anyone's mic: the route reuses `mute`'s matrix.
    let refused = client()
        .post(format!("{base}/api/rooms/sealed/release"))
        .header("authorization", guest.auth())
        .json(&json!({ "participant_id": host.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn hand_speaking_and_chat_travel_over_the_socket() {
    // W2-L4's server side, end to end: a raised hand, the active-speaker
    // signal and a chat line are each the room's own decision (the seat is the
    // author, never the frame), fanned out to everyone, and a late joiner is
    // handed the history it missed.
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "lounge", "hostuser", "", None).await;
    let ws_url = format!("{}/api/rooms/lounge/ws", base.replace("http", "ws"));

    let mut host_ws = connect_ws(&ws_url, &host.token).await.unwrap();
    let joined = next_json(&mut host_ws).await;
    assert_eq!(joined["type"], "joined");
    // The presence flags ride the roster, down and silent by default.
    assert_eq!(joined["you"]["hand_raised"], false);
    assert_eq!(joined["you"]["speaking"], false);
    // The breakout snapshot follows the join ack: this room's place in the
    // meeting tree, inactive for a plain room.
    let breakout = next_json(&mut host_ws).await;
    assert_eq!(breakout["type"], "breakout_snapshot");
    assert_eq!(breakout["snapshot"]["active"], false);
    // A joiner is always handed the room's chat, even when it is empty, so a
    // client knows it holds the whole of the history.
    let history = next_json(&mut host_ws).await;
    assert_eq!(history["type"], "chat_history");
    assert_eq!(history["lines"].as_array().unwrap().len(), 0);

    let guest = join_room(base, "lounge", "guestuser", "", None).await;
    let mut guest_ws = connect_ws(&ws_url, &guest.token).await.unwrap();
    assert_eq!(next_json(&mut guest_ws).await["you"]["role"], "guest");
    let _ = next_json(&mut guest_ws).await; // breakout_snapshot
    let _ = next_json(&mut guest_ws).await; // chat_history (empty)
    next_of_type(&mut host_ws, "peer_joined").await;

    // Raise the hand: the room decides it is news and fans it out to everyone,
    // the raiser included, so every window shows the same room.
    guest_ws
        .send(Message::text(
            json!({ "type": "set_hand", "raised": true }).to_string(),
        ))
        .await
        .unwrap();
    let frame = next_of_type(&mut guest_ws, "hand_raised").await;
    assert_eq!(frame["participant_id"], guest.participant_id);
    assert_eq!(frame["raised"], true);
    let frame = next_of_type(&mut host_ws, "hand_raised").await;
    assert_eq!(frame["participant_id"], guest.participant_id);

    // Repeating the same value is not news, so nothing is fanned out: the next
    // frame back from the raiser is the pong, not a second hand_raised.
    guest_ws
        .send(Message::text(
            json!({ "type": "set_hand", "raised": true }).to_string(),
        ))
        .await
        .unwrap();
    guest_ws
        .send(Message::text(json!({ "type": "ping" }).to_string()))
        .await
        .unwrap();
    assert_eq!(next_json(&mut guest_ws).await["type"], "pong");

    // The active-speaker signal, on the same shape.
    guest_ws
        .send(Message::text(
            json!({ "type": "speaking", "speaking": true }).to_string(),
        ))
        .await
        .unwrap();
    let frame = next_of_type(&mut guest_ws, "speaking").await;
    assert_eq!(frame["participant_id"], guest.participant_id);
    assert_eq!(frame["speaking"], true);
    let frame = next_of_type(&mut host_ws, "speaking").await;
    assert_eq!(frame["participant_id"], guest.participant_id);

    // Chat: the server trims, assigns the id, the author (from the seat, never
    // the frame) and the timestamp, and fans the line out.
    guest_ws
        .send(Message::text(
            json!({ "type": "chat_send", "text": "  hello room  " }).to_string(),
        ))
        .await
        .unwrap();
    let frame = next_of_type(&mut guest_ws, "chat").await;
    assert_eq!(frame["line"]["sender_id"], guest.participant_id);
    assert_eq!(frame["line"]["sender_name"], "guestuser");
    assert_eq!(frame["line"]["text"], "hello room", "the body is trimmed");
    assert_eq!(frame["line"]["msg_id"], "m1");
    assert!(frame["line"]["sent_at_ms"].as_u64().unwrap() > 0);
    let frame = next_of_type(&mut host_ws, "chat").await;
    assert_eq!(frame["line"]["sender_id"], guest.participant_id);
    assert_eq!(frame["line"]["msg_id"], "m1");

    // An all-whitespace body is refused and nothing is stored.
    guest_ws
        .send(Message::text(
            json!({ "type": "chat_send", "text": "   " }).to_string(),
        ))
        .await
        .unwrap();
    let err = next_of_type(&mut guest_ws, "error").await;
    assert_eq!(err["code"], "empty_message");

    // A late joiner is handed the history it missed.
    let late = join_room(base, "lounge", "latecomer", "", None).await;
    let mut late_ws = connect_ws(&ws_url, &late.token).await.unwrap();
    let _ = next_json(&mut late_ws).await; // joined
    let history = next_of_type(&mut late_ws, "chat_history").await;
    let lines = history["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["msg_id"], "m1");
    assert_eq!(lines[0]["text"], "hello room");

    // A host mute clears the speaking flag: a muted mic is never the active
    // speaker, whatever the client last reported.
    let muted = client()
        .post(format!("{base}/api/rooms/lounge/mute"))
        .header("authorization", host.auth())
        .json(&json!({ "participant_id": guest.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(muted.status(), 200);
    let _ = next_of_type(&mut guest_ws, "media_state").await;
    let _ = next_of_type(&mut host_ws, "media_state").await;

    // The room's roster now shows the guest silent with its hand still up.
    let roster: serde_json::Value = client()
        .get(format!("{base}/api/rooms/lounge/roster"))
        .header("authorization", host.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let g = roster["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["participant_id"] == guest.participant_id)
        .unwrap();
    assert_eq!(g["speaking"], false, "a muted mic is never speaking");
    assert_eq!(
        g["hand_raised"], true,
        "the hand is not the mute's business"
    );

    // A muted mic cannot talk its way back to speaking: the room refuses the
    // claim, so the next frame back is the pong, not a speaking event.
    guest_ws
        .send(Message::text(
            json!({ "type": "speaking", "speaking": true }).to_string(),
        ))
        .await
        .unwrap();
    guest_ws
        .send(Message::text(json!({ "type": "ping" }).to_string()))
        .await
        .unwrap();
    assert_eq!(next_json(&mut guest_ws).await["type"], "pong");

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn a_passcode_room_admits_by_password_and_refuses_the_wrong_one() {
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "vault", "host", "zebra-1234", None).await;
    let _ = host;

    // Wrong passcode → 403, and nothing is minted.
    let wrong = client()
        .post(format!("{base}/api/rooms/vault/join"))
        .json(&json!({ "display_name": "eve", "passcode": "wrong-pass" }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 403);

    // Missing passcode → 403 too.
    let missing = client()
        .post(format!("{base}/api/rooms/vault/join"))
        .json(&json!({ "display_name": "eve" }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 403);

    // The right one joins.
    let guest = join_room(base, "vault", "eve", "zebra-1234", None).await;
    let ws_url = format!("{}/api/rooms/vault/ws", base.replace("http", "ws"));
    let mut guest_ws = connect_ws(&ws_url, &guest.token).await.unwrap();
    assert_eq!(next_json(&mut guest_ws).await["type"], "joined");

    // A socket with no credential, and a socket with a credential that was
    // never issued, are both refused before the upgrade.
    let bare = connect_ws(&ws_url, "").await;
    assert!(bare.is_err(), "no subprotocol credential must not upgrade");
    let forged = connect_ws(&ws_url, &"0".repeat(32)).await;
    let Err(tokio_tungstenite::tungstenite::Error::Http(res)) = forged else {
        panic!("a never-issued credential must be refused");
    };
    assert_eq!(res.status(), reqwest::StatusCode::UNAUTHORIZED);

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn only_a_refused_join_spends_the_strict_budget() {
    // Two refused joins per room per minute, from 127.0.0.1; one create; a
    // generous total so the strict budget is the one under test.
    let server = spawn_with_rate(RateLimitConfig {
        failed_joins_per_room_per_minute: 2,
        join_attempts_per_address_per_minute: 1000,
        create_per_minute: 1,
    })
    .await;
    let base = &server.base;
    create_room(&server, "limited", "host", "pw-123456", None).await;

    // Successes do not spend the strict budget: a meeting arriving from one
    // NAT address is not a flood. Ten of them, all admitted.
    for i in 0..10 {
        join_room(base, "limited", &format!("guest{i}"), "pw-123456", None).await;
    }

    // A wrong password is refused as "no such room, or the password is wrong"
    // — and that refusal is what spends the strict budget.
    for _ in 0..2 {
        let wrong = client()
            .post(format!("{base}/api/rooms/limited/join"))
            .json(&json!({ "display_name": "eve", "passcode": "nope" }))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), 403);
        let body: serde_json::Value = wrong.json().await.unwrap();
        assert_eq!(
            body["error"], "no such room, or the room password is wrong",
            "the refusal must not say which half was wrong"
        );
    }

    // The next attempt for this room is refused before the password is even
    // looked at — even with the right one — and says when to come back.
    let third = client()
        .post(format!("{base}/api/rooms/limited/join"))
        .json(&json!({ "display_name": "eve", "passcode": "pw-123456" }))
        .send()
        .await
        .unwrap();
    assert_eq!(third.status(), 429);
    assert_eq!(third.headers()["retry-after"], "60");
    let body: serde_json::Value = third.json().await.unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("failed join attempts"),
        "got {body}"
    );

    // Creates have their own bucket, and the room above was this minute's one:
    // `spawn_with_rate` pins the limiter's clock, so "this minute" is a fact
    // however long the suite has been running.
    let create = client()
        .post(format!("{base}/api/rooms"))
        .json(&json!({ "room_id": "second", "display_name": "h" }))
        .send()
        .await
        .unwrap();
    assert_eq!(create.status(), 429);
    let body: serde_json::Value = create.json().await.unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("room creation attempts"),
        "got {body}"
    );

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn the_total_address_budget_caps_every_attempt_not_just_failures() {
    // Three attempts of any kind per address, and nothing else limited: the
    // total budget is the blunter backstop that bounds one address' work.
    let server = spawn_with_rate(RateLimitConfig {
        failed_joins_per_room_per_minute: 1000,
        join_attempts_per_address_per_minute: 3,
        create_per_minute: 1,
    })
    .await;
    let base = &server.base;
    create_room(&server, "open3", "host", "", None).await;

    for i in 0..3 {
        join_room(base, "open3", &format!("g{i}"), "", None).await;
    }

    // The fourth is refused even though every earlier join succeeded.
    let fourth = client()
        .post(format!("{base}/api/rooms/open3/join"))
        .json(&json!({ "display_name": "g3" }))
        .send()
        .await
        .unwrap();
    assert_eq!(fourth.status(), 429);
    assert_eq!(fourth.headers()["retry-after"], "60");
    let body: serde_json::Value = fourth.json().await.unwrap();
    assert!(
        body["error"].as_str().unwrap().contains("join attempts"),
        "got {body}"
    );

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn anonymous_mode_has_no_account_surface() {
    // Both the gate runs (anonymous and accounts) must prove this, so it asks
    // for anonymous explicitly rather than taking the harness default.
    let server = spawn_with_auth(AuthMode::Anonymous).await;
    let base = &server.base;
    for (path, body) in [
        (
            "/api/register",
            json!({ "user_id": "someone", "password": "password123" }),
        ),
        (
            "/api/login",
            json!({ "user_id": "someone", "password": "password123" }),
        ),
        ("/api/logout", json!({})),
    ] {
        let res = client()
            .post(format!("{base}{path}"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 404, "{path} must not exist in anonymous mode");
        let v: serde_json::Value = res.json().await.unwrap();
        assert!(
            v["error"].as_str().unwrap().contains("anonymous"),
            "{path}: the refusal must say why: {v}"
        );
    }
    let me = client().get(format!("{base}/api/me")).send().await.unwrap();
    assert_eq!(me.status(), 404);

    // The shell reads this before it paints, so it never has to guess from a
    // 404: the deployment says it is anonymous, and the rules it mirrors.
    let mode: serde_json::Value = client()
        .get(format!("{base}/api/mode"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mode["auth_mode"], "anonymous");
    assert_eq!(mode["room_id"]["min_len"], 4);
    assert_eq!(mode["room_id"]["max_len"], 64);
    assert_eq!(mode["room_id"]["require_all_classes"], false);
    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn accounts_mode_keeps_registration_login_and_the_creators_plan() {
    let server = spawn_with_auth(AuthMode::Accounts).await;
    let base = &server.base;

    // Register → cookie, exactly as before.
    let alice = client();
    let res = alice
        .post(format!("{base}/api/register"))
        .json(&json!({ "user_id": "alice", "password": "password123", "display_name": "alice" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("register sets a session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let me: serde_json::Value = alice
        .get(format!("{base}/api/me"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["plan"], "free");
    assert_eq!(me["limits"]["max_room_participants"], 10);

    // The same pre-paint probe, answering the other way.
    let mode: serde_json::Value = client()
        .get(format!("{base}/api/mode"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mode["auth_mode"], "accounts");

    // Creating a room needs the account: no cookie → 401.
    let anonymous = client()
        .post(format!("{base}/api/rooms"))
        .json(&json!({ "room_id": "nobody", "display_name": "x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);

    // With it, the room is created and the creator's plan fixes its cap.
    let res = alice
        .post(format!("{base}/api/rooms"))
        .header("cookie", &cookie)
        .json(&json!({ "room_id": "alices-room", "display_name": "alice" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let v: serde_json::Value = res.json().await.unwrap();
    let host = Credential {
        participant_id: v["participant_id"].as_str().unwrap().to_string(),
        token: v["token"].as_str().unwrap().to_string(),
    };
    assert!(!host.token.is_empty());

    // Participants are still anonymous participants: bob needs no account.
    let bob = join_room(base, "alices-room", "bob", "", None).await;
    assert_ne!(bob.participant_id, host.participant_id);

    // The creator's live-room quota is the account's: 2 configured, so a
    // third room is refused while the first two are live.
    for id in ["second-room", "third-room"] {
        let res = alice
            .post(format!("{base}/api/rooms"))
            .header("cookie", &cookie)
            .json(&json!({ "room_id": id, "display_name": "alice" }))
            .send()
            .await
            .unwrap();
        if id == "second-room" {
            assert_eq!(res.status(), 200);
        } else {
            assert_eq!(res.status(), 422, "the third live room must be refused");
            let v: serde_json::Value = res.json().await.unwrap();
            assert!(
                v["error"].as_str().unwrap().contains("room limit"),
                "unexpected refusal: {v}"
            );
        }
    }

    server.shutdown.send(()).unwrap();
}

/// Open a socket with the credential as the subprotocol, as a browser does:
/// `new WebSocket(url, ["or.v1", token])`.
async fn connect_ws(
    url: &str,
    token: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let mut req = url.into_client_request().unwrap();
    let offered = if token.is_empty() {
        openroom_http::ws::SUBPROTOCOL.to_string()
    } else {
        format!("{}, {token}", openroom_http::ws::SUBPROTOCOL)
    };
    req.headers_mut()
        .insert("sec-websocket-protocol", offered.parse().unwrap());
    tokio_tungstenite::connect_async(req)
        .await
        .map(|(ws, _resp)| ws)
}

async fn next_json<S>(ws: &mut S) -> serde_json::Value
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("a frame within 5s")
        .expect("the socket is open")
        .expect("a non-error frame");
    match frame {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected a text frame, got {other:?}"),
    }
}

/// Drain frames until one has the wanted `type` (roster/role chatter in
/// between is not the subject of the assertion).
async fn next_of_type<S>(ws: &mut S, wanted: &str) -> serde_json::Value
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    for _ in 0..10 {
        let frame = next_json(ws).await;
        if frame["type"] == wanted {
            return frame;
        }
    }
    panic!("no {wanted:?} frame in 10 frames");
}

/// The role of the roster entry named `name` in a frame that carries
/// `roster`, failing loudly when the frame or the entry is missing.
fn role_in<'a>(frame: &'a serde_json::Value, name: &str) -> &'a str {
    frame["roster"]
        .as_array()
        .unwrap_or_else(|| panic!("no roster array in {frame}"))
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("no entry named {name:?} in {frame}"))["role"]
        .as_str()
        .unwrap_or_else(|| panic!("role is not a string in {frame}"))
}

// -- breakout rooms -----------------------------------------------------------

/// The socket type every smoke test drives.
type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Attach a seat: the WS upgrade is what turns a join ticket into membership.
async fn seat_ws(base: &str, room: &str, token: &str) -> Ws {
    let url = format!("{}/api/rooms/{room}/ws", base.replace("http", "ws"));
    connect_ws(&url, token).await.expect("the room socket")
}

/// Drain up to `max` frames for one of the wanted `type`. Breakout broadcasts
/// put many unrelated frames in front of the one under test, so the bound is
/// the caller's, not a fixed ten.
async fn next_of_type_within(ws: &mut Ws, wanted: &str, max: usize) -> serde_json::Value {
    for _ in 0..max {
        let frame = next_json(ws).await;
        if frame["type"] == wanted {
            return frame;
        }
    }
    panic!("no {wanted:?} frame in {max} frames");
}

/// Assert no frame whose body contains `needle` arrives within `ms`.
async fn no_matching_frame_within(ws: &mut Ws, ms: u64, needle: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return;
        }
        match tokio::time::timeout(left, futures_util::StreamExt::next(ws)).await {
            Err(_) | Ok(None) => return,
            Ok(Some(Ok(Message::Text(text)))) => {
                assert!(
                    !text.contains(needle),
                    "cross-room leak of {needle:?}: {text}"
                );
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(e))) => panic!("socket error while watching for leaks: {e}"),
        }
    }
}

/// One breakout control-plane call as `token`'s participant. `action` is empty
/// for the GET status call.
async fn breakout_call(
    base: &str,
    room: &str,
    action: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> reqwest::Response {
    let path = if action.is_empty() {
        format!("{base}/api/rooms/{room}/breakout")
    } else {
        format!("{base}/api/rooms/{room}/breakout/{action}")
    };
    let mut request = if action.is_empty() {
        client().get(path)
    } else {
        client().post(path)
    };
    request = request.header("authorization", format!("Bearer {token}"));
    if let Some(body) = body {
        request = request.json(&body);
    }
    request.send().await.unwrap()
}

/// Enter `target` with a move directive's transition token, returning the
/// issued credential (the server transfers the seat atomically).
async fn transition_join(
    base: &str,
    target: &str,
    token: &str,
    transition_token: &str,
    name: &str,
) -> serde_json::Value {
    let res = client()
        .post(format!("{base}/api/rooms/{target}/join"))
        .header("authorization", format!("Bearer {token}"))
        .json(&json!({
            "display_name": name,
            "passcode": "",
            "transition_token": transition_token,
        }))
        .send()
        .await
        .unwrap();
    let status = res.status();
    let body: serde_json::Value = res.json().await.unwrap_or(serde_json::Value::Null);
    assert_eq!(status, 200, "transition join into {target} failed: {body}");
    body
}

/// The meeting tree is one seat budget: Main and every active breakout
/// together are capped, an outsider is refused at every door, and a seated
/// member's transition neither double-counts nor false-403s. Closing returns
/// everyone and the child rooms stop admitting.
#[tokio::test]
async fn breakout_tree_cap_transitions_and_return() {
    const CAP: u32 = 50;
    let server = spawn_with_cap(
        AuthMode::Anonymous,
        RateLimitConfig {
            failed_joins_per_room_per_minute: 0,
            join_attempts_per_address_per_minute: 0,
            create_per_minute: 0,
        },
        Clock::system(),
        CAP,
        None,
    )
    .await;
    let base = &server.base;
    let host = create_room(&server, "treecap", "host", "", None).await;
    let mut host_ws = seat_ws(base, "treecap", &host.token).await;
    next_of_type_within(&mut host_ws, "joined", 5).await;

    // Fill the tree: the host plus 49 seated members.
    let mut members = Vec::new();
    for i in 0..(CAP - 1) {
        let name = format!("m{i:02}");
        let cred = join_room(base, "treecap", &name, "", None).await;
        let ws = seat_ws(base, "treecap", &cred.token).await;
        members.push((name, cred, ws));
    }

    // Outsider #51: the join ticket is minted, but the seat is refused. The
    // seat is the socket attach, so the refusal is the failed WS upgrade with
    // the room's own sentence (before a breakout session exists the tree cap
    // is the room's seat cap, enforced at attach).
    let outsider = join_room(base, "treecap", "outsider", "", None).await;
    let ws_url = format!("{}/api/rooms/treecap/ws", base.replace("http", "ws"));
    let refused = connect_ws(&ws_url, &outsider.token).await;
    assert!(refused.is_err(), "the 51st seat must be refused");

    // The host opens two rooms; every non-host is assigned away from Main.
    let opened = breakout_call(
        base,
        "treecap",
        "open",
        &host.token,
        Some(json!({
            "room_count": 2,
            "mode": "auto",
            "duration_secs": 120,
            "countdown_secs": 5,
        })),
    )
    .await;
    assert_eq!(opened.status(), 200, "open: {}", opened.status());
    let snapshot: serde_json::Value = opened.json().await.unwrap();
    assert_eq!(snapshot["is_host"], true);
    let child1 = snapshot["rooms"][0]["room_id"]
        .as_str()
        .unwrap()
        .to_string();
    let child2 = snapshot["rooms"][1]["room_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Every member redeems its own directive: 49 transitions, 0 false 403s.
    let mut moved = Vec::new();
    for (name, cred, mut ws) in members {
        let directive = next_of_type_within(&mut ws, "breakout_move", 3_000).await;
        let target = directive["directive"]["target_room_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(target == child1 || target == child2, "{target}");
        let token = directive["directive"]["transition_token"]
            .as_str()
            .unwrap()
            .to_string();
        let issued = transition_join(base, &target, &cred.token, &token, &name).await;
        let child_token = issued["token"].as_str().unwrap().to_string();
        // Keep the moved seat alive in its room so the tree count holds.
        let child_ws = seat_ws(base, &target, &child_token).await;
        moved.push((child_ws, child_token));
    }

    // Still 50 unique people: the outsider is refused on Main and on the
    // child room's own door (a breakout is never a direct join).
    let outsider = client()
        .post(format!("{base}/api/rooms/treecap/join"))
        .json(&json!({ "display_name": "outsider" }))
        .send()
        .await
        .unwrap();
    assert_eq!(outsider.status(), 403);
    let direct = client()
        .post(format!("{base}/api/rooms/{child1}/join"))
        .json(&json!({ "display_name": "outsider" }))
        .send()
        .await
        .unwrap();
    assert_eq!(direct.status(), 403);

    // Close with a zero countdown: the server hands every breakout member a
    // return directive at once.
    let closed = breakout_call(
        base,
        "treecap",
        "close",
        &host.token,
        Some(json!({ "countdown_secs": 0 })),
    )
    .await;
    assert_eq!(closed.status(), 200);
    for (mut ws, token) in moved {
        let directive = next_of_type_within(&mut ws, "breakout_move", 3_000).await;
        assert_eq!(directive["directive"]["target_room_index"], 0);
        assert_eq!(directive["directive"]["target_room_id"], "treecap");
        let grant = directive["directive"]["transition_token"]
            .as_str()
            .unwrap()
            .to_string();
        transition_join(base, "treecap", &token, &grant, "back").await;
    }

    let status = breakout_call(base, "treecap", "", &host.token, None).await;
    assert_eq!(status.status(), 200);
    let snapshot: serde_json::Value = status.json().await.unwrap();
    assert_eq!(snapshot["active"], false);
    // The child room is in its reap grace and no longer admits anyone.
    let direct = client()
        .post(format!("{base}/api/rooms/{child1}/join"))
        .json(&json!({ "display_name": "late" }))
        .send()
        .await
        .unwrap();
    assert_eq!(direct.status(), 403);
}

/// Two members in two breakout rooms are two rooms: chat, help and broadcast
/// each land where the tree says, and the host keeps its powers from wherever
/// it sits.
#[tokio::test]
async fn breakout_isolation_and_host_controls() {
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "isorooms", "host", "", None).await;
    let mut host_ws = seat_ws(base, "isorooms", &host.token).await;
    next_of_type_within(&mut host_ws, "joined", 5).await;

    let alice = join_room(base, "isorooms", "alice", "", None).await;
    let mut alice_ws = seat_ws(base, "isorooms", &alice.token).await;
    let bob = join_room(base, "isorooms", "bob", "", None).await;
    let mut bob_ws = seat_ws(base, "isorooms", &bob.token).await;

    let opened = breakout_call(
        base,
        "isorooms",
        "open",
        &host.token,
        Some(json!({
            "room_count": 2,
            "mode": "manual",
            "duration_secs": 120,
            "countdown_secs": 5,
            "assignments": [
                { "participant_id": alice.participant_id, "room_index": 1 },
                { "participant_id": bob.participant_id, "room_index": 2 },
            ],
        })),
    )
    .await;
    assert_eq!(opened.status(), 200);
    let snapshot: serde_json::Value = opened.json().await.unwrap();
    let child1 = snapshot["rooms"][0]["room_id"]
        .as_str()
        .unwrap()
        .to_string();
    let child2 = snapshot["rooms"][1]["room_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(child1, child2, "two rooms are two rooms");

    // Both members move into their rooms.
    let mut alice_child = None;
    let mut bob_child = None;
    for (ws, cred, name, slot) in [
        (&mut alice_ws, &alice, "alice", 1u8),
        (&mut bob_ws, &bob, "bob", 2u8),
    ] {
        let directive = next_of_type_within(ws, "breakout_move", 300).await;
        assert_eq!(directive["directive"]["target_room_index"], slot);
        let target = directive["directive"]["target_room_id"].as_str().unwrap();
        let token = directive["directive"]["transition_token"]
            .as_str()
            .unwrap()
            .to_string();
        let issued = transition_join(base, target, &cred.token, &token, name).await;
        let child = seat_ws(base, target, issued["token"].as_str().unwrap()).await;
        if slot == 1 {
            alice_child = Some((
                child,
                issued["token"].as_str().unwrap().to_string(),
                target.to_string(),
            ));
        } else {
            bob_child = Some((
                child,
                issued["token"].as_str().unwrap().to_string(),
                target.to_string(),
            ));
        }
    }
    let (mut alice_ws, _alice_token, _) = alice_child.unwrap();
    let (mut bob_ws, bob_token, bob_room) = bob_child.unwrap();

    // A chat line in Room 1 never reaches Room 2.
    alice_ws
        .send(Message::text(
            json!({ "type": "chat_send", "text": "R1-only" }).to_string(),
        ))
        .await
        .unwrap();
    next_of_type_within(&mut alice_ws, "chat", 50).await;
    no_matching_frame_within(&mut bob_ws, 700, "R1-only").await;

    // Bob's help request reaches the host, who is sitting in Main. It is
    // addressed to the room Bob sits in: the service resolves the tree from
    // any member room, not only Main.
    let help = breakout_call(base, &bob_room, "help", &bob_token, None).await;
    assert_eq!(help.status(), 200);
    let alert = next_of_type_within(&mut host_ws, "breakout_help", 300).await;
    assert_eq!(alert["room_index"], 2);
    assert_eq!(alert["requester_name"], "bob");

    // One host mute/announce fans to every room in the tree.
    let announce = breakout_call(
        base,
        "isorooms",
        "announce",
        &host.token,
        Some(json!({ "text": "check-in" })),
    )
    .await;
    assert_eq!(announce.status(), 200);
    for ws in [&mut alice_ws, &mut bob_ws] {
        let toast = next_of_type_within(ws, "breakout_announcement", 300).await;
        assert_eq!(toast["text"], "check-in");
    }

    // A member may not announce: the host rule is checked against the tree.
    let denied = breakout_call(
        base,
        "isorooms",
        "announce",
        &bob_token,
        Some(json!({ "text": "nope" })),
    )
    .await;
    assert_eq!(denied.status(), 403);

    // Extend answers with the new tree state.
    let extended = breakout_call(
        base,
        "isorooms",
        "extend",
        &host.token,
        Some(json!({ "added_secs": 60 })),
    )
    .await;
    assert_eq!(extended.status(), 200);
    let tree: serde_json::Value = extended.json().await.unwrap();
    assert!(tree["remaining_secs"].as_u64().unwrap() >= 170, "{tree}");

    // The host hops into Room 2: its own Main socket gets the directive.
    let hop = breakout_call(
        base,
        "isorooms",
        "join",
        &host.token,
        Some(json!({ "room_index": 2 })),
    )
    .await;
    assert_eq!(hop.status(), 200);
    let directive = next_of_type_within(&mut host_ws, "breakout_move", 300).await;
    assert_eq!(directive["directive"]["target_room_index"], 2);
    let grant = directive["directive"]["transition_token"]
        .as_str()
        .unwrap()
        .to_string();
    let issued = transition_join(base, &child2, &host.token, &grant, "host").await;
    let host_child_token = issued["token"].as_str().unwrap().to_string();
    let host_child_ws = seat_ws(base, &child2, &host_child_token).await;
    // The host keeps its powers from inside a child: the call is addressed to
    // the child room and still resolves to the session.
    let from_child = breakout_call(
        base,
        &child2,
        "announce",
        &host_child_token,
        Some(json!({ "text": "from room 2" })),
    )
    .await;
    assert_eq!(from_child.status(), 200);
    drop(host_child_ws);
}

/// A breakout never outlives its parent: a 30-minute session requested in a
/// room with one minute left is clamped to the parent's deadline.
#[tokio::test]
async fn breakout_is_clamped_to_the_parents_deadline() {
    let server = spawn_with_cap(
        AuthMode::Anonymous,
        RateLimitConfig {
            failed_joins_per_room_per_minute: 0,
            join_attempts_per_address_per_minute: 0,
            create_per_minute: 0,
        },
        Clock::system(),
        10,
        Some(Duration::from_secs(60)),
    )
    .await;
    let base = &server.base;
    let host = create_room(&server, "clamp1", "host", "", None).await;
    let mut host_ws = seat_ws(base, "clamp1", &host.token).await;
    next_of_type_within(&mut host_ws, "joined", 5).await;

    let opened = breakout_call(
        base,
        "clamp1",
        "open",
        &host.token,
        Some(json!({
            "room_count": 2,
            "mode": "auto",
            "duration_secs": 1800,
            "countdown_secs": 5,
        })),
    )
    .await;
    assert_eq!(opened.status(), 200);
    let snapshot: serde_json::Value = opened.json().await.unwrap();
    let remaining = snapshot["remaining_secs"].as_u64().unwrap();
    assert!(
        remaining <= 60,
        "the 30-minute request must be clamped to the parent's deadline, got {remaining}"
    );
}

/// A member who drops inside a breakout and comes back to Main is handed its
/// assignment and a fresh grant, not stranded.
#[tokio::test]
async fn breakout_reconnect_affinity() {
    let server = spawn_server().await;
    let base = &server.base;
    let host = create_room(&server, "affinity", "host", "", None).await;
    let mut host_ws = seat_ws(base, "affinity", &host.token).await;
    next_of_type_within(&mut host_ws, "joined", 5).await;
    let guest = join_room(base, "affinity", "guest", "", None).await;
    let mut guest_ws = seat_ws(base, "affinity", &guest.token).await;

    let opened = breakout_call(
        base,
        "affinity",
        "open",
        &host.token,
        Some(json!({
            "room_count": 2,
            "mode": "auto",
            "duration_secs": 120,
            "countdown_secs": 5,
        })),
    )
    .await;
    assert_eq!(opened.status(), 200);
    let directive = next_of_type_within(&mut guest_ws, "breakout_move", 300).await;
    let target = directive["directive"]["target_room_id"]
        .as_str()
        .unwrap()
        .to_string();
    let token = directive["directive"]["transition_token"]
        .as_str()
        .unwrap()
        .to_string();
    let issued = transition_join(base, &target, &guest.token, &token, "guest").await;
    let child_token = issued["token"].as_str().unwrap().to_string();

    // The member's socket dies inside the breakout; the seat goes with it.
    let child_ws = seat_ws(base, &target, &child_token).await;
    drop(child_ws);
    drop(guest_ws);

    // Rejoining Main with the old credential is recognised, and the answer
    // carries the way back to the assigned room.
    let res = client()
        .post(format!("{base}/api/rooms/affinity/join"))
        .header("authorization", format!("Bearer {child_token}"))
        .json(&json!({ "display_name": "guest", "token": child_token }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let issued: serde_json::Value = res.json().await.unwrap();
    assert_eq!(issued["participant_id"], guest.participant_id);
    let transition = &issued["transition"];
    assert_eq!(transition["target_room_id"], target.as_str());
    assert!(!transition["transition_token"].as_str().unwrap().is_empty());
    let _ = seat_ws(base, "affinity", issued["token"].as_str().unwrap()).await;
}
