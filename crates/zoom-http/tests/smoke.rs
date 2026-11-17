//! Integration gate: a live zoomd stack (axum + app services + media thread),
//! driven over real HTTP and a real WebSocket.
//!
//! What "passes" here is the signalling path a browser walks: register →
//! session cookie → create room → WS join (cookie auth) → roster events.
//! Media ICE/SDP with a real encoder is the browser gate's job (S2a); here we
//! prove the auth and authorisation decisions around it.

use std::time::Duration;

use axum::http::header::SET_COOKIE;
use futures_util::StreamExt;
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
