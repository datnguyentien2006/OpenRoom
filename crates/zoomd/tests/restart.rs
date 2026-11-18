//! The restart proof: zoomd as a real process, killed and started again.
//!
//! The unit tests around `RoomService::with_store` prove the store's rules;
//! this proves the deployment actually uses it — that a real process's
//! `[meetings] rooms` file carries the deadline, the members' roles and the
//! lock across a genuine stop, and that a downtime which outlives the
//! deadline ends the room on the restarted process's first tick (the clock
//! jump comes from `[meetings] clock_offset_secs`, so nothing here waits
//! 30 hours).

use std::net::{TcpListener, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use zoom_http::clock;

struct Node {
    base: String,
    child: Child,
}

struct Lab {
    dir: PathBuf,
    http_port: u16,
}

impl Lab {
    /// A temp deployment: config, account store, room store, web dir.
    fn new(name: &str) -> Lab {
        let dir = std::env::temp_dir().join(format!("zoomd-restart-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("web")).unwrap();
        std::fs::write(
            dir.join("web/index.html"),
            "<!doctype html><title>t</title>",
        )
        .unwrap();
        let http_port = free_tcp_port();
        let media_port = free_udp_port();
        // Top-level keys first: after a [table] header, TOML assigns keys to
        // that table, and `accounts` must stay at the root.
        let cfg = format!(
            r#"accounts = {accounts:?}

[http]
listen = "127.0.0.1:{http_port}"
web_dir = {web_dir:?}
advertise = "127.0.0.1:{media_port}"

[auth]
session_ttl_secs = 3600
password_min_len = 8
password_max_len = 128
user_id_min_len = 3
user_id_max_len = 32

[entitlements]
default_plan = "free"
plans = [{{ id = "free", max_room_participants = 10, max_live_rooms_per_user = 2, max_meeting_duration_secs = 108000 }}]

[media]
port = {media_port}

[meetings]
tick_period_secs = 1
expiry_warning_secs = 600
rooms = {rooms:?}
clock_offset_secs = 0
"#,
            http_port = http_port,
            media_port = media_port,
            accounts = dir.join("users.json"),
            web_dir = dir.join("web"),
            rooms = dir.join("rooms.json"),
        );
        std::fs::write(dir.join("zoomd.toml"), cfg).unwrap();
        Lab { dir, http_port }
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("zoomd.toml")
    }

    fn start(&self, clock_offset_secs: i64) -> Node {
        // The offset variant rewrites the one key it needs, so the same lab
        // file serves both the survival and the overdue scenario.
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zoomd"));
        cmd.arg(self.config_path());
        if clock_offset_secs != 0 {
            self.write_clock_offset(clock_offset_secs);
            // The offset is a test instrument the binary refuses without the
            // flag (zoom_http::clock::install_offset): this lab is the one
            // place allowed to bend the clock, so it carries the flag.
            cmd.env(clock::TEST_CLOCK_ENV, "1");
        }
        let child = cmd.spawn().expect("spawn zoomd");
        Node {
            base: format!("http://127.0.0.1:{}", self.http_port),
            child,
        }
    }

    /// Rewrite the `[meetings]` clock offset in the lab's config.
    fn write_clock_offset(&self, clock_offset_secs: i64) {
        let raw = std::fs::read_to_string(self.config_path()).unwrap();
        let raw = raw.replace(
            "clock_offset_secs = 0",
            &format!("clock_offset_secs = {clock_offset_secs}"),
        );
        std::fs::write(self.config_path(), raw).unwrap();
    }
}

fn free_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Poll until the process answers HTTP, then return a client.
async fn wait_up(base: &str) -> reqwest::Client {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        if client.get(base).send().await.is_ok() {
            return client;
        }
        assert!(
            std::time::Instant::now() < until,
            "zoomd never came up at {base}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn register(base: &str, client: &reqwest::Client, user: &str) -> String {
    let res = client
        .post(format!("{base}/api/register"))
        .json(&json!({ "user_id": user, "password": "password123", "display_name": user }))
        .send()
        .await
        .unwrap_or_else(|_| panic!("register {user}"));
    assert_eq!(res.status(), 200, "register {user}");
    res.headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn login(base: &str, client: &reqwest::Client, user: &str) -> String {
    let res = client
        .post(format!("{base}/api/login"))
        .json(&json!({ "user_id": user, "password": "password123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "login {user}");
    res.headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn connect_ws(
    url: &str,
    cookie: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    try_connect_ws(url, cookie).await.expect("ws upgrade")
}

/// The fallible form: admission refusals reject the upgrade before a socket
/// exists.
async fn try_connect_ws(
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

async fn next_json<S>(ws: &mut S) -> Value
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

/// What the scenario shares: a live process, two members, a co-host
/// appointment and a locked room. The sockets come back to the caller and
/// stay open until the process is killed: a graceful disconnect is a leave,
/// and a leave gives the seat up — the crash this test simulates takes the
/// sockets, not the membership.
async fn stage_meeting(
    node: &Node,
) -> (
    String,
    Value,
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
) {
    let client = wait_up(&node.base).await;
    let a = register(&node.base, &client, "alice").await;
    let _ = register(&node.base, &client, "bob").await;

    let room: Value = client
        .post(format!("{}/api/rooms", node.base))
        .header("cookie", &a)
        .json(&json!({ "passcode": "" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["room_id"].as_str().unwrap().to_string();

    let ws_url = format!("{}/api/rooms/{room_id}/ws", node.base.replace("http", "ws"));
    let mut alice = connect_ws(&ws_url, &a).await;
    assert_eq!(next_json(&mut alice).await["you"]["role"], "host");

    let b = login(&node.base, &client, "bob").await;
    let mut bob = connect_ws(&ws_url, &b).await;
    assert_eq!(next_json(&mut bob).await["you"]["role"], "guest");
    let _ = next_json(&mut alice).await; // peer_joined

    // The state the restart must carry: a co-host appointment and a lock.
    let app = client
        .post(format!("{}/api/rooms/{room_id}/co-host", node.base))
        .header("cookie", &a)
        .json(&json!({ "user_id": "bob", "co_host": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(app.status(), 200, "co-host appointment");
    let lock = client
        .post(format!("{}/api/rooms/{room_id}/lock", node.base))
        .header("cookie", &a)
        .json(&json!({ "locked": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(lock.status(), 200, "lock");

    let state: Value = client
        .get(format!("{}/api/rooms/{room_id}/state", node.base))
        .header("cookie", &a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["state"], "active");
    assert_eq!(state["locked"], true);
    assert!(state["ends_at"].is_u64(), "the plan set a deadline");

    (room_id, state, alice, bob)
}

#[tokio::test]
async fn a_stop_and_restart_keeps_the_deadline_roles_and_lock() {
    let lab = Lab::new("survive");
    let node = lab.start(0);

    let (room_id, state_before, _alice, _bob) = stage_meeting(&node).await;
    drop(node); // the crash: sockets and process die together

    // Restart from the same files, same clock.
    let node2 = lab.start(0);
    let client = wait_up(&node2.base).await;

    // Sessions were in-memory; accounts were not. Log in again.
    let a = login(&node2.base, &client, "alice").await;
    let b = login(&node2.base, &client, "bob").await;

    // Deadline and lock, byte-identical to before the stop.
    let state: Value = client
        .get(format!("{}/api/rooms/{room_id}/state", node2.base))
        .header("cookie", &a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["state"], "active", "the room survived the restart");
    assert_eq!(state["locked"], true, "the lock survived the restart");
    assert_eq!(
        state["ends_at"], state_before["ends_at"],
        "the deadline is the meeting's own, not the restart's"
    );

    // Roles: the member-readable roster carries the appointment. The seats
    // were restored from the store, not re-earned.
    let roster: Value = client
        .get(format!("{}/api/rooms/{room_id}/roster", node2.base))
        .header("cookie", &a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let role_of = |uid: &str, roster: &Value| {
        roster["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["user_id"] == uid)
            .map(|m| m["role"].clone())
            .unwrap_or_else(|| panic!("{uid} is not on the restored roster: {roster}"))
    };
    assert_eq!(role_of("alice", &roster), "host");
    assert_eq!(
        role_of("bob", &roster),
        "cohost",
        "the co-host appointment survived the restart"
    );

    // And a member re-attaching over a real WebSocket gets the persisted
    // seat — the room does not demote them because the process died.
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws",
        node2.base.replace("http", "ws")
    );
    let mut alice = connect_ws(&ws_url, &a).await;
    assert_eq!(next_json(&mut alice).await["you"]["role"], "host");
    let mut bob = connect_ws(&ws_url, &b).await;
    assert_eq!(
        next_json(&mut bob).await["you"]["role"],
        "cohost",
        "the re-attach handed back the persisted seat"
    );
}

#[tokio::test]
async fn a_removal_survives_a_restart_until_the_host_allows_back() {
    let lab = Lab::new("removal");
    let node = lab.start(0);
    let client = wait_up(&node.base).await;
    let a = register(&node.base, &client, "alice").await;
    let _ = register(&node.base, &client, "bob").await;

    let room: Value = client
        .post(format!("{}/api/rooms", node.base))
        .header("cookie", &a)
        .json(&json!({ "passcode": "" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["room_id"].as_str().unwrap().to_string();
    let ws_url = format!("{}/api/rooms/{room_id}/ws", node.base.replace("http", "ws"));

    let mut alice = connect_ws(&ws_url, &a).await;
    assert_eq!(next_json(&mut alice).await["you"]["role"], "host");
    let b = login(&node.base, &client, "bob").await;
    let mut bob = connect_ws(&ws_url, &b).await;
    assert_eq!(next_json(&mut bob).await["you"]["role"], "guest");
    let _ = next_json(&mut alice).await; // peer_joined

    // The host removes bob; his socket is closed on the spot.
    let removed = client
        .post(format!("{}/api/rooms/{room_id}/remove", node.base))
        .header("cookie", &a)
        .json(&json!({ "user_id": "bob" }))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 200);
    // The removed socket is told why before it is closed; the room's
    // peer_left fan-out may arrive first.
    let mut saw_removed = false;
    for _ in 0..5 {
        let frame = next_json(&mut bob).await;
        if frame["type"] == "removed" {
            saw_removed = true;
            break;
        }
    }
    assert!(saw_removed, "the removed member must be told why");

    drop(node); // the crash: no graceful shutdown, sockets just die
    let node2 = lab.start(0);
    let client2 = wait_up(&node2.base).await;
    let a = login(&node2.base, &client2, "alice").await;
    let b = login(&node2.base, &client2, "bob").await;
    let ws_url2 = format!(
        "{}/api/rooms/{room_id}/ws",
        node2.base.replace("http", "ws")
    );

    // The tombstone was in the store: the removed member is still refused
    // after the restart, before any socket is opened.
    assert!(
        try_connect_ws(&ws_url2, &b).await.is_err(),
        "the removal must survive the restart (ADR-0017)"
    );

    // The host's explicit allow-back clears it, and bob rejoins as a guest.
    let allowed = client2
        .post(format!("{}/api/rooms/{room_id}/allow-back", node2.base))
        .header("cookie", &a)
        .json(&json!({ "user_id": "bob" }))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), 200);
    let mut bob = connect_ws(&ws_url2, &b).await;
    assert_eq!(
        next_json(&mut bob).await["you"]["role"],
        "guest",
        "allow-back after a restart must readmit"
    );
}

#[tokio::test]
async fn a_downtime_that_outlives_the_deadline_ends_the_room() {
    let lab = Lab::new("overdue");
    let node = lab.start(0);

    let (room_id, state_before, _alice, _bob) = stage_meeting(&node).await;
    drop(node); // the crash

    // Restart with the clock 40 hours ahead: past the 30-hour deadline that
    // was fixed at creation. The first tick must end the meeting — with the
    // server's reason, not a host's.
    let node2 = lab.start(40 * 3600);
    let client = wait_up(&node2.base).await;
    let a = login(&node2.base, &client, "alice").await;

    // The deadline check runs on the ticker (1 s here); poll the state until
    // it lands, with a deadline of its own.
    let until = std::time::Instant::now() + Duration::from_secs(15);
    let state: Value = loop {
        let s: Value = client
            .get(format!("{}/api/rooms/{room_id}/state", node2.base))
            .header("cookie", &a)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if s["state"] == "ended" {
            break s;
        }
        assert!(
            std::time::Instant::now() < until,
            "the overdue room was never ended: {s}"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    };

    assert_eq!(
        state["ends_at"], state_before["ends_at"],
        "creation-fixed deadline"
    );
    assert_eq!(
        state["ended_by"], "expired",
        "the server ended it, not a host"
    );

    // And a join cannot re-enter a room that is over: the upgrade is refused
    // before a socket exists.
    let b = login(&node2.base, &client, "bob").await;
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws",
        node2.base.replace("http", "ws")
    );
    let refused = try_connect_ws(&ws_url, &b).await;
    assert!(
        refused.is_err(),
        "a join into an ended room must be refused"
    );
}

/// The gate on the gate: a config carrying a clock offset — the shape of a
/// test kit someone copied into a deployment — must not start without the
/// test flag. The overdue test above is the other half: with the flag, the
/// same offset is honoured and the deadline really does land.
#[test]
fn a_nonzero_clock_offset_without_the_test_flag_is_refused() {
    let lab = Lab::new("clock-refused");
    lab.write_clock_offset(40 * 3600);

    let mut child = Command::new(env!("CARGO_BIN_EXE_zoomd"))
        .arg(lab.config_path())
        .env_remove(clock::TEST_CLOCK_ENV)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn zoomd");

    // The refusal is supposed to be prompt. Bounded anyway: a server that
    // starts with a bent clock and stays up is the failure this test exists
    // to catch, and it must be reported, not waited on.
    let until = std::time::Instant::now() + Duration::from_secs(15);
    while child.try_wait().expect("try_wait").is_none() {
        if std::time::Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("zoomd started with a nonzero clock offset and no test flag");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = child.wait_with_output().expect("collect output");
    assert!(
        !out.status.success(),
        "a refused clock offset must fail the start"
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains(clock::TEST_CLOCK_ENV),
        "the failure must name the flag that would allow it: {text}"
    );
}
