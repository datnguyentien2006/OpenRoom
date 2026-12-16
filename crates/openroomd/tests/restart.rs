//! The restart proof: openroomd as a real process, killed and started again.
//!
//! The unit tests around `RoomService::with_store` prove the store's rules;
//! this proves the deployment actually uses it — that a real process's
//! `[meetings] rooms` file carries the deadline, the members' roles, the lock
//! and the tombstones across a genuine stop, and that a downtime which
//! outlives the deadline ends the room on the restarted process's first tick
//! (the clock jump comes from `[meetings] clock_offset_secs`, so nothing here
//! waits out the configured deadline).
//!
//! Identity is a participant credential (ADR-0019), so "the same person comes
//! back" means "the same token is presented to the new process". The store
//! holds only the digest, which is what makes that possible without the file
//! being a set of keys.

use std::io::{Read, Write};
use std::net::UdpSocket;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::Duration;

use futures_util::StreamExt;
use openroom_http::clock;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

struct Node {
    base: String,
    child: Child,
}

struct Lab {
    dir: PathBuf,
}

impl Lab {
    /// A temp deployment: config, room store, web dir.
    fn new(name: &str) -> Lab {
        let dir = std::env::temp_dir().join(format!("openroomd-restart-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("web")).unwrap();
        std::fs::write(
            dir.join("web/index.html"),
            "<!doctype html><title>t</title>",
        )
        .unwrap();
        let media_port = free_udp_port();
        // Top-level keys first: after a [table] header, TOML assigns keys to
        // that table, and `accounts` must stay at the root.
        let cfg = format!(
            r#"accounts = {accounts:?}

[http]
listen = "127.0.0.1:0"
web_dir = {web_dir:?}
advertise = "127.0.0.1:{media_port}"

[auth]
session_ttl_secs = 3600
password_min_len = 8
password_max_len = 128
user_id_min_len = 3
user_id_max_len = 32

[entitlements]
default_plan = "bounded"
plans = [
  {{ id = "bounded", max_room_participants = 20, max_live_rooms_per_user = 2, max_meeting_duration_secs = 108000 }},
  {{ id = "unlimited", max_room_participants = 20, max_live_rooms_per_user = 2, max_meeting_duration_secs = 0 }},
]

[media]
port = {media_port}

[meetings]
tick_period_secs = 1
expiry_warning_secs = 600
rooms = {rooms:?}
clock_offset_secs = 0
auth_mode = "anonymous"
"#,
            media_port = media_port,
            accounts = dir.join("users.json"),
            web_dir = dir.join("web"),
            rooms = dir.join("rooms.json"),
        );
        std::fs::write(dir.join("openroomd.toml"), cfg).unwrap();
        Lab { dir }
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("openroomd.toml")
    }

    /// Start openroomd with its stdout and stderr captured to `log`, so a test can
    /// inspect what the process actually logged.
    fn start_logging(&self, log: &std::path::Path) -> Node {
        self.spawn(false, log)
    }

    fn start(&self, clock_offset_secs: i64) -> Node {
        // The offset variant rewrites the one key it needs, so the same lab
        // file serves both the survival and the overdue scenario.
        let bent_clock = clock_offset_secs != 0;
        if bent_clock {
            self.write_clock_offset(clock_offset_secs);
        }
        self.spawn(bent_clock, &self.dir.join("openroomd.log"))
    }

    /// Spawn the node and return it on the address it actually bound.
    ///
    /// The config asks for port 0, so the kernel picks and no test ever guesses
    /// a port it does not own. The child logs `openroomd listening bound=<addr>` the
    /// moment the socket exists, and that line is the lab's only source of the
    /// address: there is no window in which a different process could answer
    /// for this one, because nothing else knows which port was chosen.
    ///
    /// A child that exits before it logs — a taken UDP media port, or a config
    /// the binary refuses — is reported with its own log rather than waited on.
    fn spawn(&self, bent_clock: bool, log: &std::path::Path) -> Node {
        let out = std::fs::File::create(log).expect("create the log file");
        let err = out.try_clone().expect("clone the log handle");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_openroomd"));
        cmd.arg(self.config_path()).stdout(out).stderr(err);
        // The offset is a test instrument the binary refuses without the flag
        // (openroom_http::clock::install_offset): this lab is the one place allowed
        // to bend the clock, so it carries the flag.
        if bent_clock {
            cmd.env(clock::TEST_CLOCK_ENV, "1");
        }
        let mut child = cmd.spawn().expect("spawn openroomd");

        let until = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let text = std::fs::read_to_string(log).unwrap_or_default();
            if let Some(addr) = bound_address(&text) {
                return Node {
                    base: format!("http://{addr}"),
                    child,
                };
            }
            if let Ok(Some(status)) = child.try_wait() {
                let _ = child.wait();
                panic!(
                    "openroomd exited ({status}) before it logged an address:\n{}",
                    log_tail(&text)
                );
            }
            assert!(
                std::time::Instant::now() < until,
                "openroomd never logged a bound address:\n{}",
                log_tail(&text)
            );
            std::thread::sleep(Duration::from_millis(50));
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

    /// Choose which configured plan the anonymous default is, so a test can run
    /// under the unlimited plan as well as the bounded one.
    fn write_default_plan(&self, plan: &str) {
        let raw = std::fs::read_to_string(self.config_path()).unwrap();
        let raw = raw.replace(
            "default_plan = \"bounded\"",
            &format!("default_plan = {plan:?}"),
        );
        std::fs::write(self.config_path(), raw).unwrap();
    }
}

fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The address from the child's `openroomd listening` line, if it has logged one.
///
/// Parsed rather than pattern-matched against a fixed prefix, because the log
/// may carry ANSI escapes when tracing is writing to a terminal.
fn bound_address(log: &str) -> Option<String> {
    let at = log.find("openroomd listening")?;
    let rest = &log[at..];
    let start = rest.find("127.0.0.1:")?;
    let tail = &rest[start..];
    let end = tail
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ':'))
        .unwrap_or(tail.len());
    Some(tail[..end].to_string())
}

/// The last few lines of a log, for a failure message that says what happened.
fn log_tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().rev().take(8).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join("\n")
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
            "openroomd never came up at {base}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// What the server hands a participant: the public id and the secret.
#[derive(Clone, Debug)]
struct Credential {
    participant_id: String,
    token: String,
}

impl Credential {
    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }
}

/// Create the room as its host. No account: the ID is the host's choice.
async fn create_room(base: &str, client: &reqwest::Client, room_id: &str) -> Credential {
    let res = client
        .post(format!("{base}/api/rooms"))
        .json(&json!({ "room_id": room_id, "display_name": "alice", "passcode": "" }))
        .send()
        .await
        .unwrap_or_else(|_| panic!("create room {room_id}"));
    assert_eq!(res.status(), 200, "create room {room_id}");
    let v: Value = res.json().await.unwrap();
    Credential {
        participant_id: v["participant_id"].as_str().unwrap().to_string(),
        token: v["token"].as_str().unwrap().to_string(),
    }
}

/// The HTTP join: the credential the client presents to the socket.
async fn join_room(base: &str, client: &reqwest::Client, room_id: &str, name: &str) -> Credential {
    let res = client
        .post(format!("{base}/api/rooms/{room_id}/join"))
        .json(&json!({ "display_name": name }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "join as {name}");
    let v: Value = res.json().await.unwrap();
    Credential {
        participant_id: v["participant_id"].as_str().unwrap().to_string(),
        token: v["token"].as_str().unwrap().to_string(),
    }
}

async fn connect_ws(
    url: &str,
    token: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    try_connect_ws(url, token).await.expect("ws upgrade")
}

/// The fallible form: admission refusals reject the upgrade before a socket
/// exists.
async fn try_connect_ws(
    url: &str,
    token: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let mut req = url.into_client_request().unwrap();
    req.headers_mut().insert(
        "sec-websocket-protocol",
        format!("{}, {token}", openroom_http::ws::SUBPROTOCOL)
            .parse()
            .unwrap(),
    );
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
    Credential,
    Credential,
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
) {
    let client = wait_up(&node.base).await;
    let alice = create_room(&node.base, &client, "restart-lab").await;

    let ws_url = format!(
        "{}/api/rooms/restart-lab/ws",
        node.base.replace("http", "ws")
    );
    let mut alice_ws = connect_ws(&ws_url, &alice.token).await;
    assert_eq!(next_json(&mut alice_ws).await["you"]["role"], "host");

    let bob = join_room(&node.base, &client, "restart-lab", "bob").await;
    let mut bob_ws = connect_ws(&ws_url, &bob.token).await;
    assert_eq!(next_json(&mut bob_ws).await["you"]["role"], "guest");
    let _ = next_json(&mut alice_ws).await; // peer_joined

    // The state the restart must carry: a co-host appointment and a lock.
    let app = client
        .post(format!("{}/api/rooms/restart-lab/co-host", node.base))
        .header("authorization", alice.auth())
        .json(&json!({ "participant_id": bob.participant_id, "co_host": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(app.status(), 200, "co-host appointment");
    let lock = client
        .post(format!("{}/api/rooms/restart-lab/lock", node.base))
        .header("authorization", alice.auth())
        .json(&json!({ "locked": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(lock.status(), 200, "lock");

    let state: Value = client
        .get(format!("{}/api/rooms/restart-lab/state", node.base))
        .header("authorization", alice.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["state"], "active");
    assert_eq!(state["locked"], true);
    // The deadline is deliberately not asserted here: it is the plan's fact,
    // and the unlimited-plan test runs this same staging with none.

    (
        "restart-lab".to_string(),
        state,
        alice,
        bob,
        alice_ws,
        bob_ws,
    )
}

#[tokio::test]
async fn a_stop_and_restart_keeps_the_deadline_roles_and_lock() {
    let lab = Lab::new("survive");
    let node = lab.start(0);

    let (room_id, state_before, alice, bob, _alice_ws, _bob_ws) = stage_meeting(&node).await;
    assert!(
        state_before["ends_at"].is_u64(),
        "the bounded default plan sets a deadline"
    );
    drop(node); // the crash: sockets and process die together

    // Restart from the same files, same clock. Nothing is re-registered: the
    // participants are their tokens, and the tokens were never in the process.
    let node2 = lab.start(0);
    let client = wait_up(&node2.base).await;

    // Deadline and lock, byte-identical to before the stop.
    let state: Value = client
        .get(format!("{}/api/rooms/{room_id}/state", node2.base))
        .header("authorization", alice.auth())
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
        .header("authorization", alice.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let role_of = |pid: &str, roster: &Value| {
        roster["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["participant_id"] == pid)
            .map(|m| m["role"].clone())
            .unwrap_or_else(|| panic!("{pid} is not on the restored roster: {roster}"))
    };
    assert_eq!(role_of(&alice.participant_id, &roster), "host");
    assert_eq!(
        role_of(&bob.participant_id, &roster),
        "cohost",
        "the co-host appointment survived the restart"
    );

    // And a member re-attaching over a real WebSocket gets the persisted
    // seat — the room does not demote them because the process died. The
    // credential is the only thing the client kept.
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws",
        node2.base.replace("http", "ws")
    );
    let mut alice_ws = connect_ws(&ws_url, &alice.token).await;
    assert_eq!(next_json(&mut alice_ws).await["you"]["role"], "host");
    let mut bob_ws = connect_ws(&ws_url, &bob.token).await;
    assert_eq!(
        next_json(&mut bob_ws).await["you"]["role"],
        "cohost",
        "the re-attach handed back the persisted seat"
    );
}

#[tokio::test]
async fn a_removal_survives_a_restart_until_the_host_allows_back() {
    let lab = Lab::new("removal");
    let node = lab.start(0);
    let client = wait_up(&node.base).await;
    let alice = create_room(&node.base, &client, "removal-lab").await;
    let ws_url = format!(
        "{}/api/rooms/removal-lab/ws",
        node.base.replace("http", "ws")
    );

    let mut alice_ws = connect_ws(&ws_url, &alice.token).await;
    assert_eq!(next_json(&mut alice_ws).await["you"]["role"], "host");
    let bob = join_room(&node.base, &client, "removal-lab", "bob").await;
    let mut bob_ws = connect_ws(&ws_url, &bob.token).await;
    assert_eq!(next_json(&mut bob_ws).await["you"]["role"], "guest");
    let _ = next_json(&mut alice_ws).await; // peer_joined

    // The host removes bob; his socket is closed on the spot.
    let removed = client
        .post(format!("{}/api/rooms/removal-lab/remove", node.base))
        .header("authorization", alice.auth())
        .json(&json!({ "participant_id": bob.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 200);
    // The removed socket is told why before it is closed; the room's
    // peer_left fan-out may arrive first.
    let mut saw_removed = false;
    for _ in 0..5 {
        let frame = next_json(&mut bob_ws).await;
        if frame["type"] == "removed" {
            saw_removed = true;
            break;
        }
    }
    assert!(saw_removed, "the removed member must be told why");

    drop(node); // the crash: no graceful shutdown, sockets just die
    let node2 = lab.start(0);
    let client2 = wait_up(&node2.base).await;
    let ws_url2 = format!(
        "{}/api/rooms/removal-lab/ws",
        node2.base.replace("http", "ws")
    );

    // The tombstone was in the store (as a digest): the removed credential is
    // still refused by the new process, on both admission paths — the HTTP
    // join a retrying tab uses, and the socket upgrade.
    let refused = client2
        .post(format!("{}/api/rooms/removal-lab/join", node2.base))
        .json(&json!({ "display_name": "bob", "token": bob.token }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.status(),
        403,
        "the HTTP join must refuse a removed credential after a restart"
    );
    let body: Value = refused.json().await.unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("removed"),
        "the refusal must name the reason: {body}"
    );
    assert!(
        try_connect_ws(&ws_url2, &bob.token).await.is_err(),
        "the socket path must refuse the removed credential after a restart (ADR-0017)"
    );

    // Only the host's explicit allow-back clears it. The host is the same
    // person because the same credential is the room's host key.
    let allowed = client2
        .post(format!("{}/api/rooms/removal-lab/allow-back", node2.base))
        .header("authorization", alice.auth())
        .json(&json!({ "participant_id": bob.participant_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), 200);

    // The door is open again: bob joins (fresh seat, same secret) and gets a
    // guest seat. The seat is not restored — the removal ended it.
    let back = join_room(&node2.base, &client2, "removal-lab", "bob").await;
    let mut bob_ws = connect_ws(&ws_url2, &back.token).await;
    assert_eq!(
        next_json(&mut bob_ws).await["you"]["role"],
        "guest",
        "allow-back after a restart must readmit"
    );
}

#[tokio::test]
async fn a_downtime_that_outlives_the_deadline_ends_the_room() {
    let lab = Lab::new("overdue");
    let node = lab.start(0);

    let (room_id, state_before, alice, bob, _alice_ws, _bob_ws) = stage_meeting(&node).await;
    assert!(
        state_before["ends_at"].is_u64(),
        "the bounded default plan sets a deadline"
    );
    drop(node); // the crash

    // Restart with the clock 40 hours ahead: past the bounded plan's 30-hour
    // deadline that was fixed at creation. The first tick must end the meeting
    // — with the server's reason, not a host's.
    let node2 = lab.start(40 * 3600);
    let client = wait_up(&node2.base).await;

    // The deadline check runs on the ticker (1 s here); poll the state until
    // it lands, with a deadline of its own.
    let until = std::time::Instant::now() + Duration::from_secs(15);
    let state: Value = loop {
        let s: Value = client
            .get(format!("{}/api/rooms/{room_id}/state", node2.base))
            .header("authorization", alice.auth())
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

    // And a join cannot re-enter a room that is over: the HTTP join answers
    // 410, and the socket upgrade is refused before it exists.
    let refused = client
        .post(format!("{}/api/rooms/{room_id}/join", node2.base))
        .json(&json!({ "display_name": "bob", "token": bob.token }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 410, "an ended room is gone");
    let ws_url = format!(
        "{}/api/rooms/{room_id}/ws",
        node2.base.replace("http", "ws")
    );
    assert!(
        try_connect_ws(&ws_url, &bob.token).await.is_err(),
        "a join into an ended room must be refused"
    );
}

/// The shipped default plan has no duration, so a room with people in it is
/// never ended or warned by the clock, however far it moves. The deadline is a
/// property of the plan, not a universal rule.
#[tokio::test]
async fn an_unlimited_plan_never_ends_a_seated_room_however_far_the_clock_moves() {
    let lab = Lab::new("unlimited");
    lab.write_default_plan("unlimited");
    let node = lab.start(0);

    let (room_id, state_before, alice, _bob, _alice_ws, _bob_ws) = stage_meeting(&node).await;
    assert!(
        state_before["ends_at"].is_null(),
        "the unlimited plan sets no deadline: {state_before}"
    );
    drop(node); // the crash

    // 40 hours ahead: past the deadline the bounded plan would have set. The
    // first tick — and several after it — must leave this room alone.
    let node2 = lab.start(40 * 3600);
    let client = wait_up(&node2.base).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let state: Value = client
        .get(format!("{}/api/rooms/{room_id}/state", node2.base))
        .header("authorization", alice.auth())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        state["state"], "active",
        "an unlimited meeting must never end on the clock: {state}"
    );
    assert!(state["ends_at"].is_null());
}

/// The credential is a secret: it is presented to the socket as a subprotocol
/// name, and it must never reach the process log. This runs a real process,
/// creates a room, connects a socket with the token, and greps the log it
/// wrote.
#[tokio::test]
async fn the_participant_token_never_appears_in_the_process_log() {
    let lab = Lab::new("log-redaction");
    let log = lab.dir.join("openroomd.log");
    let node = lab.start_logging(&log);
    let client = wait_up(&node.base).await;

    // The token is minted for, and presented to, a real socket.
    let host = create_room(&node.base, &client, "log-lab").await;
    let ws_url = format!("{}/api/rooms/log-lab/ws", node.base.replace("http", "ws"));
    let mut host_ws = connect_ws(&ws_url, &host.token).await;
    assert_eq!(next_json(&mut host_ws).await["you"]["role"], "host");

    // The process has logged by now (poll for its startup line, so the test is
    // not racing the write), and the live log is read while the process runs.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let text = loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.contains("openroomd up") {
            break text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "openroomd never logged its startup line: {text:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        !text.contains(&host.token),
        "the participant token must never be written to the log"
    );
}

/// The harness proof: a lab's node is the one on the address the child bound.
///
/// The config asks the kernel for a port (`listen = "127.0.0.1:0"`), so no test
/// guesses a number another process might already own. This asserts both halves
/// of that: the address the lab talks to is the one the child logged, and the
/// process answering there serves the page this lab wrote — not a sibling's
/// node, which is what a guessed port can hand you.
#[test]
fn the_lab_follows_the_address_the_child_bound() {
    let lab = Lab::new("bound-address");
    let node = lab.start(0);

    let log = std::fs::read_to_string(lab.dir.join("openroomd.log")).unwrap();
    let bound = bound_address(&log).expect("the child logged the address it bound");
    assert!(
        node.base.ends_with(&bound),
        "base {} is not the bound address {bound}",
        node.base
    );
    assert!(
        !bound.ends_with(":0"),
        "the bound address must be a real port, not the config's 0: {bound}"
    );
    let config = std::fs::read_to_string(lab.config_path()).unwrap();
    assert!(
        config.contains("listen = \"127.0.0.1:0\""),
        "the config must leave the choice to the kernel: {config}"
    );

    let addr = node.base.trim_start_matches("http://").to_string();
    let mut stream = std::net::TcpStream::connect(&addr).expect("connect to the node");
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut body = String::new();
    stream.read_to_string(&mut body).unwrap();
    assert!(
        body.contains("<title>t</title>"),
        "the node on the bound address must be this lab's: {body:?}"
    );
}

/// The deployment's clock is the wall clock, whatever the file says.
///
/// Two clocks live in this process and only one of them is a test instrument.
/// The rate limiter's is `Clock::system()` — a literal in the binary's `App`
/// construction (`main.rs`), and `FileConfig` has no field that names it, so a
/// TOML key is an unknown field serde skips rather than a setting. The meeting
/// clock is the wall clock plus `[meetings] clock_offset_secs`, and that one is
/// refused without the test flag (the test below). Neither can be pinned by a
/// file alone.
///
/// This is the observable half: a room opened under a config that tries every
/// plausible name for a frozen clock still reports the real time in its
/// `joined` frame, so the timestamps a client ticks from are the server's.
#[tokio::test]
async fn a_config_cannot_pin_the_deployment_clock() {
    let lab = Lab::new("hostile-clock");
    let raw = std::fs::read_to_string(lab.config_path()).unwrap();
    // Root-level spellings, then the same names inside [meetings]: an unknown
    // field must be ignored, never silently applied.
    let raw = raw
        .replace(
            "[http]",
            "rate_clock = \"fixed\"\nrate_clock_at = 0\n\n[http]",
        )
        .replace(
            "auth_mode = \"anonymous\"",
            "auth_mode = \"anonymous\"\nrate_clock = \"fixed\"\nclock_fixed_at = 0",
        );
    std::fs::write(lab.config_path(), raw).unwrap();

    let node = lab.start(0);
    let client = wait_up(&node.base).await;
    let alice = create_room(&node.base, &client, "clock-room").await;
    let ws_url = format!(
        "{}/api/rooms/clock-room/ws",
        node.base.replace("http", "ws")
    );
    let mut ws = connect_ws(&ws_url, &alice.token).await;
    let joined = next_json(&mut ws).await;

    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    for key in ["started_at", "server_now"] {
        let at = joined[key]
            .as_i64()
            .unwrap_or_else(|| panic!("joined.{key} is missing: {joined}"));
        assert!(
            (at - wall).abs() < 120,
            "joined.{key} = {at} must be the wall clock ({wall}), not a pinned \
             value — the config cannot choose the deployment's clock: {joined}"
        );
    }
}

/// The gate on the gate: a config carrying a clock offset — the shape of a
/// test kit someone copied into a deployment — must not start without the
/// test flag. The overdue test above is the other half: with the flag, the
/// same offset is honoured and the deadline really does land.
#[test]
fn a_nonzero_clock_offset_without_the_test_flag_is_refused() {
    let lab = Lab::new("clock-refused");
    lab.write_clock_offset(40 * 3600);

    let mut child = Command::new(env!("CARGO_BIN_EXE_openroomd"))
        .arg(lab.config_path())
        .env_remove(clock::TEST_CLOCK_ENV)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn openroomd");

    // The refusal is supposed to be prompt. Bounded anyway: a server that
    // starts with a bent clock and stays up is the failure this test exists
    // to catch, and it must be reported, not waited on.
    let until = std::time::Instant::now() + Duration::from_secs(15);
    while child.try_wait().expect("try_wait").is_none() {
        if std::time::Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("openroomd started with a nonzero clock offset and no test flag");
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
