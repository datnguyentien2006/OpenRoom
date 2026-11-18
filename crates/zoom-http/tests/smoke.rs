//! Integration gate: a live zoomd stack (axum + app services + media thread),
//! driven over real HTTP and a real WebSocket.
//!
//! What "passes" here is the signalling path a browser walks: register →
//! session cookie → create room → WS join (cookie auth) → roster events.
//! Media ICE/SDP with a real encoder is the browser gate's job (S2a); here we
//! prove the auth and authorisation decisions around it.

use std::time::Duration;

use axum::http::header::SET_COOKIE;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use zoom_app::auth::{AuthConfig, AuthService, MemoryAccountStore};
use zoom_app::entitle::EntitlementService;
use zoom_app::hub::Hub;
use zoom_app::rooms::RoomService;
use zoom_domain::entitle::{Entitlements, Limits, Plan, PlanId};
use zoom_http::App;

struct TestServer {
    base: String,
    shutdown: tokio::sync::oneshot::Sender<()>,
}

async fn spawn_server() -> TestServer {
    // Real limits from a constructed table — the test configures them exactly
    // like zoomd does; no service-side defaults exist to lean on.
    let table = Entitlements::new(
        vec![Plan {
            id: PlanId::new("free"),
            limits: Limits {
                max_room_participants: 10,
                max_live_rooms_per_user: 2,
                max_meeting_duration: None,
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

    let web_dir = std::env::temp_dir().join("zoom-http-test-web");
    std::fs::create_dir_all(&web_dir).unwrap();
    std::fs::write(
        web_dir.join("index.html"),
        "<!doctype html><title>t</title>",
    )
    .unwrap();

    // Port 0: the OS assigns the media socket; no test collisions.
    let media = zoom_media::spawn(
        "127.0.0.1:0".parse().unwrap(),
        0,
        zoom_media::Config::default(),
    )
    .unwrap();

    let app = App {
        auth: AuthService::new(MemoryAccountStore::new(), auth_cfg).into(),
        entitle: entitle.into(),
        rooms: RoomService::new().into(),
        hub: Hub::new(),
        media,
        web_dir,
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let server = axum::serve(listener, zoom_http::api::router(std::sync::Arc::new(app)))
            .with_graceful_shutdown(async {
                let _ = rx.await;
            });
        let _ = server.await;
    });

    TestServer {
        base: format!("http://{addr}"),
        shutdown: tx,
    }
}

/// Register and return the captured session cookie for raw-header use
/// (the WS client does not share reqwest's cookie store).
async fn register(base: &str, user: &str) -> (reqwest::Client, String) {
    let client = reqwest::Client::new();
    let res = client
        .post(format!("{base}/api/register"))
        .json(&json!({ "user_id": user, "password": "password123", "display_name": user }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "register: {}", res.status());
    let cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("login sets a session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    (client, cookie)
}

#[tokio::test]
async fn register_login_rooms_and_ws_walk_the_browser_path() {
    let server = spawn_server().await;

    // Register → cookie.
    let (client, cookie) = register(&server.base, "alice").await;

    // The cookie resolves /api/me with plan + limits.
    let me: serde_json::Value = client
        .get(format!("{}/api/me", server.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["plan"], "free");
    assert_eq!(me["limits"]["max_room_participants"], 10);

    // Create a room.
    let room: serde_json::Value = client
        .post(format!("{}/api/rooms", server.base))
        .header("cookie", &cookie)
        .json(&json!({ "passcode": "" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["room_id"].as_str().unwrap().to_string();
    assert!(!room_id.is_empty());

    // A second user joins over WS; the first frame is the Joined ack with a
    // roster that seats them.
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws",
        server.base.replace("http", "ws")
    );
    let mut req = ws_url.clone().into_client_request().unwrap();
    let (_client2, cookie2) = register(&server.base, "bob").await;
    req.headers_mut().insert("cookie", cookie2.parse().unwrap());
    let (mut ws, _resp) = tokio_tungstenite::connect_async(req).await.unwrap();

    let joined = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let msg: serde_json::Value = match joined {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected text frame, got {other:?}"),
    };
    assert_eq!(msg["type"], "joined");
    assert_eq!(msg["you"]["user_id"], "bob");
    assert_eq!(msg["you"]["role"], "guest");

    // The media thread's stats endpoint is authenticated: no cookie → 401.
    let stats = client
        .get(format!("{}/api/media/stats", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(stats.status(), 401);

    // Non-member SDP attempt → 403 (membership is the media authorisation).
    let (_client3, cookie3) = register(&server.base, "carol").await;
    let offer = client
        .post(format!("{}/api/rooms/{room_id}/offer", server.base))
        .header("cookie", &cookie3)
        .json(&json!({ "kind": "pub", "sdp": { "type": "offer", "sdp": "v=0\r\n" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(offer.status(), 403);

    // Unknown path falls back to the shell (SPA refresh behaviour).
    let shell = client
        .get(format!("{}/some/deep/link", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(shell.status(), 200);
    assert!(shell.text().await.unwrap().contains("<title>"));

    server.shutdown.send(()).unwrap();
}

#[tokio::test]
async fn moderation_is_enforced_over_http_and_fans_out() {
    let server = spawn_server().await;
    let (host_client, host_cookie) = register(&server.base, "hostuser").await;
    let room: serde_json::Value = host_client
        .post(format!("{}/api/rooms", server.base))
        .header("cookie", &host_cookie)
        .json(&json!({ "passcode": "", "mute_mode": "strict" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["room_id"].as_str().unwrap().to_string();
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws",
        server.base.replace("http", "ws")
    );

    let mut host_ws = connect_ws(&ws_url, &host_cookie).await.unwrap();
    let joined = next_json(&mut host_ws).await;
    assert_eq!(joined["you"]["role"], "host");
    // This room is the strict rule's proof; the test below covers the
    // default (allow).
    assert_eq!(joined["mute_mode"], "strict");

    let (guest_client, guest_cookie) = register(&server.base, "guestuser").await;
    let mut guest_ws = connect_ws(&ws_url, &guest_cookie).await.unwrap();
    assert_eq!(next_json(&mut guest_ws).await["you"]["role"], "guest");
    // The host learns about the guest.
    assert_eq!(next_json(&mut host_ws).await["type"], "peer_joined");

    // A guest may not lock the room, and the refusal names the rule.
    let denied = guest_client
        .post(format!("{}/api/rooms/{room_id}/lock", server.base))
        .header("cookie", &guest_cookie)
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
    let locked = host_client
        .post(format!("{}/api/rooms/{room_id}/lock", server.base))
        .header("cookie", &host_cookie)
        .json(&json!({ "locked": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(locked.status(), 200);
    let frame = next_of_type(&mut guest_ws, "room_locked").await;
    assert_eq!(frame["locked"], true);

    // A new account cannot enter a locked room.
    let (_c3, cookie3) = register(&server.base, "latenew").await;
    let refused = connect_ws(&ws_url, &cookie3).await;
    assert!(
        refused.is_err(),
        "a locked room must refuse the upgrade for a newcomer"
    );

    // Mute: the guest's own client is told, with the roster's real state.
    let muted = host_client
        .post(format!("{}/api/rooms/{room_id}/mute", server.base))
        .header("cookie", &host_cookie)
        .json(&json!({ "user_id": "guestuser" }))
        .send()
        .await
        .unwrap();
    assert_eq!(muted.status(), 200);
    let frame = next_of_type(&mut guest_ws, "media_state").await;
    assert_eq!(frame["user_id"], "guestuser");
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
    assert_eq!(frame["user_id"], "guestuser");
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
    let transferred = host_client
        .post(format!("{}/api/rooms/{room_id}/host", server.base))
        .header("cookie", &host_cookie)
        .json(&json!({ "user_id": "guestuser" }))
        .send()
        .await
        .unwrap();
    assert_eq!(transferred.status(), 200);
    let _ = next_of_type(&mut host_ws, "role_changed").await;
    let _ = next_of_type(&mut host_ws, "role_changed").await;

    // The new host may appoint a co-host; the demoted old host may not.
    let appointed = guest_client
        .post(format!("{}/api/rooms/{room_id}/co-host", server.base))
        .header("cookie", &guest_cookie)
        .json(&json!({ "user_id": "hostuser", "co_host": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(appointed.status(), 200);
    let denied = host_client
        .post(format!("{}/api/rooms/{room_id}/co-host", server.base))
        .header("cookie", &host_cookie)
        .json(&json!({ "user_id": "guestuser", "co_host": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403, "a co-host cannot appoint co-hosts");

    // Removal: the old host is told, and their socket closes.
    let removed = guest_client
        .post(format!("{}/api/rooms/{room_id}/remove", server.base))
        .header("cookie", &guest_cookie)
        .json(&json!({ "user_id": "hostuser" }))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 200);
    let frame = next_of_type(&mut host_ws, "removed").await;
    assert_eq!(frame["room_id"], room_id);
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
    let state = host_client
        .get(format!("{}/api/rooms/{room_id}/state", server.base))
        .header("cookie", &host_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(state.status(), 403);

    // ADR-0017: the removal holds against a rejoin. The join path is the WS
    // upgrade (an HTTP GET that is refused before any socket opens); assert
    // the status and the reason, not merely "it failed" — "your socket did
    // not open" is also what a wrong passcode, a lock or a full room looks
    // like.
    let refused = connect_ws(&ws_url, &host_cookie).await;
    let Err(tokio_tungstenite::tungstenite::Error::Http(res)) = refused else {
        panic!("a removed member must be refused at the HTTP upgrade");
    };
    assert_eq!(
        res.status(),
        reqwest::StatusCode::FORBIDDEN,
        "the HTTP join path must refuse a removed member"
    );
    let body = res
        .body()
        .as_ref()
        .map(|b| String::from_utf8_lossy(b).to_string())
        .unwrap_or_default();
    assert!(
        body.to_lowercase().contains("removed"),
        "the refusal must name the reason, not the generic refusal: {body}"
    );

    // The removal is per-user: a newcomer is unaffected. (Unlock first —
    // the lock from earlier would refuse them for the other reason.)
    let unlocked = guest_client
        .post(format!("{}/api/rooms/{room_id}/lock", server.base))
        .header("cookie", &guest_cookie)
        .json(&json!({ "locked": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(unlocked.status(), 200);
    let (_c4, cookie4) = register(&server.base, "newcomer").await;
    let mut newcomer_ws = connect_ws(&ws_url, &cookie4).await.unwrap();
    assert_eq!(next_json(&mut newcomer_ws).await["you"]["role"], "guest");

    // Only the host's explicit allow-back clears it — and the cleared user
    // rejoins as a fresh guest seat (the old co-host appointment ended with
    // the removal).
    let allowed = guest_client
        .post(format!("{}/api/rooms/{room_id}/allow-back", server.base))
        .header("cookie", &guest_cookie)
        .json(&json!({ "user_id": "hostuser" }))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), 200);
    let mut ex_host = connect_ws(&ws_url, &host_cookie).await.unwrap();
    let joined = next_json(&mut ex_host).await;
    assert_eq!(
        joined["you"]["role"], "guest",
        "a fresh seat after allow-back"
    );

    // The lock is a separate fact and still holds; restore it for the final
    // read so the persisted-shape assertions stay as they were.
    let relocked = guest_client
        .post(format!("{}/api/rooms/{room_id}/lock", server.base))
        .header("cookie", &guest_cookie)
        .json(&json!({ "locked": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(relocked.status(), 200);

    let state: serde_json::Value = guest_client
        .get(format!("{}/api/rooms/{room_id}/state", server.base))
        .header("cookie", &guest_cookie)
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
async fn a_create_without_mute_mode_makes_an_allow_room() {
    // ADR-0018, rule one: the wire default. A create body with no mute_mode is
    // an allow room. Rule two (a stored snapshot with no mute_mode is strict)
    // is deliberately the opposite and lives in zoom-app's store path, where a
    // missing field is a migration case rather than a product default.
    let server = spawn_server().await;
    let (client, cookie) = register(&server.base, "hostuser").await;

    let room: serde_json::Value = client
        .post(format!("{}/api/rooms", server.base))
        .header("cookie", &cookie)
        .json(&json!({ "passcode": "" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["room_id"].as_str().unwrap().to_string();
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws",
        server.base.replace("http", "ws")
    );

    // The policy is in the join frame and in the room state; both read the
    // room the create call built.
    let mut host_ws = connect_ws(&ws_url, &cookie).await.unwrap();
    assert_eq!(
        next_json(&mut host_ws).await["mute_mode"],
        "allow",
        "an absent mute_mode must be the product default (allow)"
    );

    let state: serde_json::Value = client
        .get(format!("{}/api/rooms/{room_id}/state", server.base))
        .header("cookie", &cookie)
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
async fn an_allow_mode_room_lets_the_guest_take_their_mic_back() {
    // ADR-0018: the mode is chosen at creation and changes only what the
    // participant's own unmute means. The host's action is the same in both
    // modes; the escape is what differs.
    let server = spawn_server().await;
    let (host_client, host_cookie) = register(&server.base, "hostuser").await;

    // An unknown mode is refused rather than silently treated as the default.
    let bad = host_client
        .post(format!("{}/api/rooms", server.base))
        .header("cookie", &host_cookie)
        .json(&json!({ "passcode": "", "mute_mode": "sometimes" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    assert!(
        bad.json::<serde_json::Value>().await.unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("mute_mode")
    );

    let room: serde_json::Value = host_client
        .post(format!("{}/api/rooms", server.base))
        .header("cookie", &host_cookie)
        // No mute_mode: allow is the default (ADR-0018), which is the point of
        // this test. The explicit value is accepted too and pinned by the
        // unknown-mode refusal below.
        .json(&json!({ "passcode": "" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["room_id"].as_str().unwrap().to_string();
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws",
        server.base.replace("http", "ws")
    );

    let mut host_ws = connect_ws(&ws_url, &host_cookie).await.unwrap();
    assert_eq!(next_json(&mut host_ws).await["mute_mode"], "allow");

    let (guest_client, guest_cookie) = register(&server.base, "guestuser").await;
    let mut guest_ws = connect_ws(&ws_url, &guest_cookie).await.unwrap();
    let joined = next_json(&mut guest_ws).await;
    assert_eq!(joined["you"]["role"], "guest");
    assert_eq!(joined["you"]["host_muted"], false);
    let _ = next_json(&mut host_ws).await; // peer_joined

    // The host mutes: the room reports down and marks it forced.
    let muted = host_client
        .post(format!("{}/api/rooms/{room_id}/mute", server.base))
        .header("cookie", &host_cookie)
        .json(&json!({ "user_id": "guestuser" }))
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
    let state: serde_json::Value = guest_client
        .get(format!("{}/api/rooms/{room_id}/state", server.base))
        .header("cookie", &guest_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["mute_mode"], "allow");

    server.shutdown.send(()).unwrap();
}

async fn connect_ws(
    url: &str,
    cookie: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let mut req = url.into_client_request().unwrap();
    req.headers_mut().insert("cookie", cookie.parse().unwrap());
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

#[tokio::test]
async fn wrong_passcode_never_upgrades_the_socket() {
    let server = spawn_server().await;
    let (client, cookie) = register(&server.base, "dave").await;

    let room: serde_json::Value = client
        .post(format!("{}/api/rooms", server.base))
        .header("cookie", &cookie)
        .json(&json!({ "passcode": "zebra-1234" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["room_id"].as_str().unwrap().to_string();

    let (_c2, cookie2) = register(&server.base, "eve").await;
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws?passcode=wrong-pass",
        server.base.replace("http", "ws")
    );
    let mut req = ws_url.clone().into_client_request().unwrap();
    req.headers_mut().insert("cookie", cookie2.parse().unwrap());
    let res = tokio_tungstenite::connect_async(req).await;
    assert!(
        res.is_err(),
        "join with a wrong passcode must be refused before upgrade"
    );

    // The right passcode gets in.
    let mut req2 = ws_url
        .replace("wrong-pass", "zebra-1234")
        .into_client_request()
        .unwrap();
    req2.headers_mut()
        .insert("cookie", cookie2.parse().unwrap());
    let (mut ws, _resp) = tokio_tungstenite::connect_async(req2).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match first {
        Message::Text(t) => assert_eq!(
            serde_json::from_str::<serde_json::Value>(&t).unwrap()["type"],
            "joined"
        ),
        other => panic!("expected text frame, got {other:?}"),
    }

    server.shutdown.send(()).unwrap();
}
