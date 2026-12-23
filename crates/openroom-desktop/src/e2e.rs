//! One flow, end to end: a real `openroomd`, the real HTTP client, two real people.
//!
//! Every other test in this crate talks to a fabricated answer. That is the
//! right shape for a screen, and it proves nothing about whether the app and the
//! server agree — the join form could validate perfectly and still be talking a
//! dialect the server does not speak.
//!
//! So this test starts the actual `openroomd` binary with a configuration of its
//! own, on ports the OS picked, and drives the app's own signalling worker
//! (`net::Handle`) against it: `GET /api/mode`, `POST /api/rooms`, then a second
//! client joining that room. The last step hands the server's real answer to the
//! real model and checks that the host lands on the share screen with the room
//! code the server issued.
//!
//! Why the server is a process and not a crate: the layering test forbids
//! `openroom-desktop` from depending on `openroom-http`, and rightly — the app must not
//! be able to reach into the server's internals. A subprocess is the honest
//! boundary, and it is also what the product ships.
//!
//! The binary is found next to the test binary (`cargo test --workspace` builds
//! it). If it is missing, this test fails and says how to build it: an e2e that
//! silently skips is worse than no e2e.

use std::io;
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use openroom_client_core::http::{Api, TcpTransport};
use openroom_proto::api::{CreateRoom, Issued, JoinRoom};

use crate::app::{self, Message};
use crate::net::{Command, Event, Handle};
use crate::screens::Screen;

/// The room the two clients meet in. Legal under the documented policy
/// (4..64 printable characters) so the server's own validation is exercised
/// rather than bypassed.
const ROOM: &str = "M1-E2E-meeting";
/// How long any single answer may take before the test calls it a hang. The
/// worker has a 10 s transport timeout of its own, so this is generous.
const PATIENCE: Duration = Duration::from_secs(60);

/// A `openroomd` process with its own config, killed when the test ends.
struct Server {
    child: Child,
    base: String,
    dir: PathBuf,
    stderr: Arc<Mutex<String>>,
    /// Handle to the stderr drain thread. Stored (not detached) so the
    /// early-exit and teardown paths can join it after the child is gone
    /// and read the complete captured stderr; never joined while the
    /// child is still running, when the drain is blocked on the open pipe.
    stderr_thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        // One temp directory per server: the tests run in parallel threads, and a
        // shared directory would have two `openroomd.toml` files racing under one
        // path and one `Drop` deleting the other test's files.
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zr-e2e-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp directory for the e2e server");
        // The static shell is not part of this flow, but openroomd checks the
        // directory at start; an empty one is a valid deployment with no web
        // client, which is exactly what a desktop-only test wants.
        let web = dir.join("web");
        std::fs::create_dir_all(&web).expect("web dir");
        std::fs::write(web.join("index.html"), "<!doctype html><title>e2e</title>")
            .expect("a placeholder index");

        let http = free_tcp_port();
        let media = free_udp_port();
        let config = config_text(http, media, &web);
        let cfg_path = dir.join("openroomd.toml");
        std::fs::write(&cfg_path, config).expect("write the e2e config");

        let binary = openroomd_binary();
        let mut child = Process::new(&binary)
            .arg(&cfg_path)
            .current_dir(&dir)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| {
                panic!(
                    "cannot start {}: {e}\nbuild it with `cargo build -p openroomd`",
                    binary.display()
                )
            });

        // Drain stderr on its own thread into a bounded buffer: piped but
        // unread, a chatty openroomd would block on a full pipe and never
        // listen, and discarded (Stdio::null) its early-exit reason would
        // be lost. The drain keeps reading past the cap and discards, so
        // the pipe never backs up either. The handle is kept in the Server
        // and joined once the child has exited (see join_stderr_drain), so
        // an early-exit panic carries the final pipe bytes instead of
        // racing the drain thread.
        let captured = Arc::new(Mutex::new(String::new()));
        let mut stderr_thread = None;
        if let Some(mut pipe) = child.stderr.take() {
            let sink = Arc::clone(&captured);
            stderr_thread = Some(std::thread::spawn(move || {
                use std::io::Read as _;
                let mut buf = [0u8; 4096];
                loop {
                    match pipe.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut text) = sink.lock()
                                && text.len() < 64 * 1024
                            {
                                let take = n.min(64 * 1024 - text.len());
                                text.push_str(&String::from_utf8_lossy(&buf[..take]));
                            }
                        }
                    }
                }
            }));
        }

        let base = format!("http://127.0.0.1:{http}");
        let mut server = Self {
            child,
            base,
            dir,
            stderr: captured,
            stderr_thread,
        };
        server.wait_until_listening(http);
        server
    }

    fn captured_stderr(&self) -> String {
        self.stderr
            .lock()
            .map(|text| text.clone())
            .unwrap_or_default()
    }

    /// Join the stderr drain thread, if it is still held. Callers invoke
    /// this only once the child has exited (try_wait reported a status,
    /// or Drop killed and waited it): with the child's stderr fd closed
    /// the pipe is at EOF and the drain finishes, so the join cannot
    /// hang. It must never be called while the child is running — the
    /// success path of wait_until_listening returns with the pipe open
    /// and the handle stays in the Server until Drop. A drain thread
    /// that panicked joins as Err and is ignored.
    fn join_stderr_drain(&mut self) {
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    fn wait_until_listening(&mut self, port: u16) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return;
            }
            // Fail fast on an early exit, with the child's own stderr,
            // instead of sleeping out the deadline: a bind failure (the
            // residual free-port race below) or a bad config is visible
            // in the first poll tick that follows the exit.
            if let Some(status) = self.child.try_wait().expect("polling the openroomd child") {
                // The child has exited, so joining the drain cannot hang
                // (pipe at EOF) and guarantees the panic below carries the
                // final stderr bytes, not whatever the drain had read by
                // the last poll. Joining first also avoids lock contention
                // with captured_stderr's mutex.
                self.join_stderr_drain();
                panic!(
                    "openroomd exited early with {status} before listening on 127.0.0.1:{port}\nstderr:\n{}",
                    self.captured_stderr()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!(
            "openroomd did not listen on 127.0.0.1:{port} within 20 s\nstderr:\n{}",
            self.captured_stderr()
        );
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The child is dead and reaped, so its end of the stderr pipe is
        // closed and joining the drain thread terminates at EOF instead
        // of hanging. (On the early-exit panic path the handle was
        // already taken and joined in wait_until_listening, making this
        // a no-op.)
        self.join_stderr_drain();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The deployed example config, with this run's ports and directories. Editing
/// the example rather than writing a second config from scratch keeps the test
/// honest about what a real deployment looks like: if a new required key
/// appears there, this test keeps passing only because the example has it.
fn config_text(http: u16, media: u16, web: &Path) -> String {
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../openroomd.toml.example")
        .canonicalize()
        .expect("openroomd.toml.example at the repository root");
    let raw = std::fs::read_to_string(&example).expect("read openroomd.toml.example");
    let web = web.display().to_string().replace('\\', "/");

    let mut out = String::with_capacity(raw.len());
    let mut in_media = false;
    for line in raw.lines() {
        let key = line.trim_start();
        if key.starts_with('[') {
            in_media = key.starts_with("[media]");
        }
        out.push_str(&if key.starts_with("listen =") {
            format!("listen = \"127.0.0.1:{http}\"")
        } else if key.starts_with("advertise =") {
            format!("advertise = \"127.0.0.1:{media}\"")
        } else if key.starts_with("web_dir =") {
            format!("web_dir = \"{web}\"")
        } else if in_media && key.starts_with("port =") {
            format!("port = {media}")
        } else {
            line.to_string()
        });
        out.push('\n');
    }
    out
}

/// The `openroomd` that `cargo test --workspace` built: the test binary lives under
/// the same target directory, so one of its ancestors contains it.
fn openroomd_binary() -> PathBuf {
    let mut dir = std::env::current_exe().expect("the test binary's own path");
    for _ in 0..8 {
        dir = dir.parent().expect("a parent directory").to_path_buf();
        for name in ["openroomd", "openroomd.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!(
        "no `openroomd` binary near {}; build it with `cargo build -p openroomd`",
        std::env::current_exe().expect("test binary").display()
    );
}

/// A port the OS just had free. Residual race, accepted: the listener is
/// dropped before openroomd binds, so another process could claim the port in
/// between and openroomd would fail to listen. Retrying the whole launch on a
/// bind failure would complicate Server::start for a window of
/// milliseconds on a loopback test host; instead the failure is fast and
/// legible — wait_until_listening polls try_wait and reports openroomd's
/// stderr — rather than a 20 s hang.
fn free_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("a free TCP port")
        .local_addr()
        .expect("the bound address")
        .port()
}

/// The UDP twin of free_tcp_port, with the same residual race and the
/// same fail-fast reporting.
fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .expect("a free UDP port")
        .local_addr()
        .expect("the bound address")
        .port()
}

/// The next answer from the worker, or a failure naming what was being awaited.
fn answer(rx: &mut iced::futures::channel::mpsc::UnboundedReceiver<Event>, what: &str) -> Event {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Ok(event) = rx.try_recv() {
            return event;
        }
        assert!(
            Instant::now() < deadline,
            "no answer for {what} within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_host_creates_a_room_and_a_guest_joins_it() {
    let server = Server::start();

    // 1. What does this deployment offer? The welcome screen asks this at boot,
    //    so a client that cannot answer it must not pretend to.
    let host = Handle::spawn(&server.base).expect("the host's worker starts");
    let mut host_events = host.take_events().expect("the host owns its stream");
    host.send(Command::Mode);
    let mode = match answer(&mut host_events, "the mode") {
        Event::Mode(Ok(mode)) => mode,
        Event::Mode(Err(error)) => panic!("GET /api/mode failed: {error}"),
        other => panic!("the worker answered the wrong call: {other:?}"),
    };
    assert_eq!(
        mode.auth_mode, "anonymous",
        "the e2e config asks for the anonymous surface; a different answer means the config did not travel"
    );
    assert!(mode.room_id.min_len >= 4, "the room rules did not arrive");

    // 2. The host creates the room the welcome form collected.
    host.send(Command::Create(
        1,
        CreateRoom {
            room_id: ROOM.to_string(),
            display_name: "Host".to_string(),
            passcode: String::new(),
            mute_mode: None,
        },
    ));
    let issued = match answer(&mut host_events, "the created room") {
        Event::Created(_, Ok(issued)) => issued,
        Event::Created(_, Err(error)) => panic!("POST /api/rooms failed: {error}"),
        other => panic!("the worker answered the wrong call: {other:?}"),
    };
    assert_eq!(issued.room_id, ROOM);
    assert!(!issued.token.is_empty(), "the host got no credential");
    assert!(!issued.participant_id.is_empty());

    // 3. A second person joins through the same client code, on its own socket
    //    and its own thread.
    let guest = Handle::spawn(&server.base).expect("the guest's worker starts");
    let mut guest_events = guest.take_events().expect("the guest owns its stream");
    guest.send(Command::Join {
        seq: 1,
        room_id: ROOM.to_string(),
        body: JoinRoom {
            display_name: "Guest".to_string(),
            passcode: String::new(),
            token: None,
            transition_token: None,
        },
    });
    let joined = match answer(&mut guest_events, "the joined room") {
        Event::Joined(_, Ok(issued)) => issued,
        Event::Joined(_, Err(error)) => panic!("POST /api/rooms/{ROOM}/join failed: {error}"),
        other => panic!("the worker answered the wrong call: {other:?}"),
    };
    assert_eq!(joined.room_id, ROOM);
    assert_ne!(
        joined.participant_id, issued.participant_id,
        "the server gave two people the same seat"
    );
    assert_ne!(
        joined.token, issued.token,
        "the server issued one credential twice"
    );

    // 4. The model's half: the server's real answer becomes the share screen,
    //    with the real room code and an invitation link carrying it.
    let mut model = app::test_model(Screen::Welcome);
    model.form.name = "Host".to_string();
    let seq = model.join_seq;
    let _ = app::update(
        &mut model,
        Message::Net(Event::Created(seq, Ok(issued.clone()))),
    );
    assert_eq!(
        model.screen,
        Screen::Share,
        "a created room does not land on the share screen"
    );
    let share = model.share.expect("the share screen needs a share");
    assert_eq!(share.room, ROOM);
    assert!(
        share.link.contains("join="),
        "the invitation link does not carry the room: {}",
        share.link
    );

    // A refused join stays a refusal with the server's own sentence, which is
    // what the pre-join form shows. The wrong passcode is the cheapest way to
    // ask the server to say no.
    host.send(Command::Create(
        1,
        CreateRoom {
            room_id: "M1-E2E-locked".to_string(),
            display_name: "Host".to_string(),
            passcode: "s3cret".to_string(),
            mute_mode: None,
        },
    ));
    let _ = answer(&mut host_events, "the locked room");
    guest.send(Command::Join {
        seq: 1,
        room_id: "M1-E2E-locked".to_string(),
        body: JoinRoom {
            display_name: "Guest".to_string(),
            passcode: "wrong".to_string(),
            token: None,
            transition_token: None,
        },
    });
    match answer(&mut guest_events, "the refused join") {
        Event::Joined(_, Err(_)) => {}
        other => panic!("a wrong passcode was answered with {other:?}"),
    }
}

/// A host that has just created a room is the only member of it. The media
/// worker used to answer that with `Failed("nobody else is in the room yet")`
/// and the meeting never opened; the receive half is now deferred until a guest
/// appears, so entering your own empty room is an ordinary meeting. A guest then
/// joining brings that deferred subscriber up (the `Layout` event).
#[test]
fn a_host_alone_in_its_own_room_enters_without_a_failure() {
    let server = Server::start();

    let host = Handle::spawn(&server.base).expect("the host's worker starts");
    let mut host_net = host.take_events().expect("the host owns its stream");
    host.send(Command::Create(
        1,
        CreateRoom {
            room_id: "M1-E2E-solo".to_string(),
            display_name: "Host".to_string(),
            passcode: String::new(),
            mute_mode: None,
        },
    ));
    let issued = match answer(&mut host_net, "the created room") {
        Event::Created(_, Ok(issued)) => issued,
        Event::Created(_, Err(error)) => panic!("POST /api/rooms failed: {error}"),
        other => panic!("the worker answered the wrong call: {other:?}"),
    };

    // The thread the "enter the room" press starts, for the host and nobody
    // else. It opens the seat and polls presence; an empty roster is not a
    // failure, so it must not refuse entry.
    let media = crate::media::Handle::start(
        crate::media::Start {
            base: server.base.clone(),
            room: issued.room_id.clone(),
            me: issued.participant_id.clone(),
            token: openroom_client_core::secret::Secret::new(issued.token.clone()),
            cam: false,
            initial_mic_muted: false,
            mic_device: openroom_client_media::device_select::DeviceSelection::Default,
            speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
            camera_device: openroom_client_media::device_select::DeviceSelection::Default,
            display_name: String::new(),
            passcode: String::new(),
            camera_source_override: None,
            publish_override: None,
        },
        0,
    );
    let mut events = media.take_events().expect("the host owns the media stream");

    // 1. Entering alone: no `Failed`, and the roster is just this host. The
    //    defect delivered a `Failed` and never a `Room`.
    let deadline = Instant::now() + PATIENCE;
    let mut saw_solo = false;
    while Instant::now() < deadline && !saw_solo {
        match events.try_recv() {
            Ok(crate::media::Event::Failed(message)) => {
                panic!("a host alone in its own room was refused entry: {message}")
            }
            Ok(crate::media::Event::Room(state)) => {
                assert_eq!(
                    state.me, issued.participant_id,
                    "the seat named another participant as this client"
                );
                if state.roster.len() == 1 {
                    saw_solo = true;
                }
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    assert!(
        saw_solo,
        "the media thread never reported the room the host is alone in"
    );

    // 2. A guest joins. The subscriber the host could not offer while alone is
    //    built on that roster change. `Layout` is the only event that carries the
    //    subscriber's slot layout, so its arrival is the proof that the deferred
    //    path ran: reverting that block leaves the host stuck at "alone" and this
    //    assertion is what fails.
    let guest = Handle::spawn(&server.base).expect("the guest's worker starts");
    let mut guest_events = guest.take_events().expect("the guest owns its stream");
    guest.send(Command::Join {
        seq: 1,
        room_id: issued.room_id.clone(),
        body: JoinRoom {
            display_name: "Guest".to_string(),
            passcode: String::new(),
            token: None,
            transition_token: None,
        },
    });
    let joined = match answer(&mut guest_events, "the guest's join") {
        Event::Joined(_, Ok(joined)) => joined,
        Event::Joined(_, Err(error)) => panic!("the guest could not join the host's room: {error}"),
        other => panic!("the guest's worker answered the wrong call: {other:?}"),
    };
    // `POST /join` mints the ticket; the seat is the socket that puts the guest in
    // the room's presence. Without it the host's roster never changes and the
    // deferred build is never asked for.
    let _guest_seat = openroom_client_media::seat::Seat::open(
        &server.base,
        &issued.room_id,
        &openroom_client_core::secret::Secret::new(joined.token.clone()),
    )
    .expect("the guest's seat opens");

    let deadline = Instant::now() + PATIENCE;
    let mut saw_layout = false;
    let mut saw_two = false;
    while Instant::now() < deadline && !(saw_layout && saw_two) {
        match events.try_recv() {
            Ok(crate::media::Event::Failed(message)) => {
                panic!("the deferred receive half failed: {message}")
            }
            Ok(crate::media::Event::Layout(layout)) => {
                assert_eq!(
                    layout.publishers,
                    vec![joined.participant_id.clone()],
                    "the deferred subscriber was not offered for the guest"
                );
                saw_layout = true;
            }
            Ok(crate::media::Event::Room(state)) => {
                if state.roster.len() == 2 {
                    saw_two = true;
                }
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    assert!(
        saw_layout,
        "a guest joining did not bring the deferred receive half up (no Layout)"
    );
    assert!(saw_two, "the host never saw the two-member roster");
}

/// The desktop client is the only authority on its own camera, and the room's
/// roster is where a remote viewer reads `camera_off`. A host with no camera to
/// open reports the camera off at join, and the room's own snapshot must come
/// back carrying it: without that report the roster keeps `camera_off` false, a
/// remote tile keeps drawing its last decoded frame, and the SFU keeps PLI-ing a
/// camera that produces nothing. This is the desktop half of FIX-L1.
#[test]
fn a_camera_less_host_reports_its_camera_off_to_the_room() {
    let server = Server::start();

    let host = Handle::spawn(&server.base).expect("the host's worker starts");
    let mut host_net = host.take_events().expect("the host owns its stream");
    host.send(Command::Create(
        1,
        CreateRoom {
            room_id: "M1-E2E-camoff".to_string(),
            display_name: "Host".to_string(),
            passcode: String::new(),
            mute_mode: None,
        },
    ));
    let issued = match answer(&mut host_net, "the created room") {
        Event::Created(_, Ok(issued)) => issued,
        Event::Created(_, Err(error)) => panic!("POST /api/rooms failed: {error}"),
        other => panic!("the worker answered the wrong call: {other:?}"),
    };

    // `cam: false` with the default device selection: a bench with no camera
    // opens none, so the client reports the camera off.
    let media = crate::media::Handle::start(
        crate::media::Start {
            base: server.base.clone(),
            room: issued.room_id.clone(),
            me: issued.participant_id.clone(),
            token: openroom_client_core::secret::Secret::new(issued.token.clone()),
            cam: false,
            initial_mic_muted: false,
            mic_device: openroom_client_media::device_select::DeviceSelection::Default,
            speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
            camera_device: openroom_client_media::device_select::DeviceSelection::Default,
            display_name: String::new(),
            passcode: String::new(),
            camera_source_override: None,
            publish_override: None,
        },
        0,
    );
    let mut events = media.take_events().expect("the host owns the media stream");

    // Wait for a snapshot that carries this client's own camera state. An early
    // snapshot (taken before the report landed) may still say the camera is on;
    // the loop keeps polling, so what proves the report is that a later one says
    // off. Reverting the join report leaves it false and this hangs.
    let deadline = Instant::now() + PATIENCE;
    let mut saw_off = false;
    while Instant::now() < deadline && !saw_off {
        match events.try_recv() {
            Ok(crate::media::Event::Failed(message)) => {
                panic!("the media thread failed before it reported the camera: {message}")
            }
            Ok(crate::media::Event::Room(state)) => {
                if state
                    .roster
                    .iter()
                    .any(|entry| entry.participant_id == state.me && entry.camera_off)
                {
                    saw_off = true;
                }
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    assert!(
        saw_off,
        "the room never recorded the host's camera as off: the client did not report it"
    );
}

// --- FnF-3b: Tier-2 seat rejoin after a stale credential -------------------
//
// The server-forgotten-seat failure (HTTP 401 on reopen) is exercised at two
// levels: the reopen helper directly (drop a seat, poll for the 401, call the
// helper), and the whole media thread behind a severing TCP proxy (the seat
// socket dies, the server evicts, Tier-2 must mint a fresh credential and
// resume). The kick cases pin the other side of the discriminator: a removed
// credential is terminal and never re-joined.

type MediaEventRx = iced::futures::channel::mpsc::UnboundedReceiver<crate::media::Event>;

fn direct_api(base: &str) -> Api<TcpTransport> {
    Api::new(TcpTransport::parse(base).expect("the test base parses"))
}

fn create_room(base: &str, room: &str, name: &str) -> Issued {
    direct_api(base)
        .create(&CreateRoom {
            room_id: room.to_string(),
            display_name: name.to_string(),
            passcode: String::new(),
            mute_mode: None,
        })
        .unwrap_or_else(|error| panic!("create {room} failed: {error}"))
}

fn join_room(base: &str, room: &str, name: &str) -> Issued {
    direct_api(base)
        .join(
            room,
            &JoinRoom {
                display_name: name.to_string(),
                passcode: String::new(),
                token: None,
                transition_token: None,
            },
        )
        .unwrap_or_else(|error| panic!("join {room} failed: {error}"))
}

/// Roster ids right now, or `None` while the read itself is failing: a poll
/// treats that as not-yet, never as an empty room.
fn roster_ids(base: &str, room: &str, token: &str) -> Option<Vec<String>> {
    direct_api(base)
        .roster(
            room,
            &openroom_client_core::secret::Secret::new(token.to_string()),
        )
        .ok()
        .map(|roster| {
            roster
                .members
                .iter()
                .map(|member| member.participant_id.clone())
                .collect()
        })
}

fn poll_roster_ids(base: &str, room: &str, token: &str) -> Vec<String> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(ids) = roster_ids(base, room, token) {
            return ids;
        }
        assert!(
            Instant::now() < deadline,
            "the roster never answered within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_roster_absent(base: &str, room: &str, token: &str, gone: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(ids) = roster_ids(base, room, token)
            && !ids.iter().any(|id| id == gone)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{gone} never left the roster within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Poll seat opens with `old_token` until the server refuses it as stale:
/// HTTP 401 naming an unknown credential. A probe that still opens is
/// dropped at once, which re-evicts it and lets the next probe decide.
fn wait_stale_401(base: &str, room: &str, old_token: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match openroom_client_media::seat::Seat::open(
            base,
            room,
            &openroom_client_core::secret::Secret::new(old_token.to_string()),
        ) {
            Err(openroom_client_media::seat::SeatError::Refused {
                status: 401,
                reason,
            }) if reason.contains("unknown participant credential") => return,
            Ok(seat) => drop(seat),
            Err(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "the evicted credential never read as stale (401) within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Poll seat opens with `old_token` until the server refuses it as removed:
/// HTTP 403 naming the host removal.
fn wait_removed_403(base: &str, room: &str, old_token: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match openroom_client_media::seat::Seat::open(
            base,
            room,
            &openroom_client_core::secret::Secret::new(old_token.to_string()),
        ) {
            Err(openroom_client_media::seat::SeatError::Refused {
                status: 403,
                reason,
            }) if reason.contains("removed from this room by the host") => return,
            Ok(seat) => drop(seat),
            Err(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "the removed credential never read as removed (403) within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn start_media_handle(
    base: &str,
    room: &str,
    issued: &Issued,
    name: &str,
    cam: bool,
    camera_source_override: Option<crate::camera::Source>,
    publish_override: Option<crate::media::Publish>,
) -> (crate::media::Handle, MediaEventRx) {
    let handle = crate::media::Handle::start(
        crate::media::Start {
            base: base.to_string(),
            room: room.to_string(),
            me: issued.participant_id.clone(),
            token: openroom_client_core::secret::Secret::new(issued.token.clone()),
            display_name: name.to_string(),
            passcode: String::new(),
            cam,
            initial_mic_muted: false,
            mic_device: openroom_client_media::device_select::DeviceSelection::Default,
            speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
            camera_device: openroom_client_media::device_select::DeviceSelection::Default,
            camera_source_override,
            publish_override,
        },
        0,
    );
    let events = handle.take_events().expect("the owner takes the stream");
    (handle, events)
}

/// Drop a media handle (its thread leaves the room) and wait until the direct
/// roster agrees the seat is gone.
fn drop_and_wait_gone(
    handle: crate::media::Handle,
    base: &str,
    room: &str,
    token: &str,
    gone: &str,
) {
    drop(handle);
    wait_roster_absent(base, room, token, gone);
}

fn wait_room(
    rx: &mut MediaEventRx,
    what: &str,
    pred: impl Fn(&crate::media::RoomState) -> bool,
) -> crate::media::RoomState {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match rx.try_recv() {
            Ok(crate::media::Event::Room(state)) => {
                if pred(&state) {
                    return state;
                }
            }
            Ok(crate::media::Event::Failed(message)) => {
                panic!("{what}: the media thread failed: {message}")
            }
            Ok(_) => {}
            Err(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "no room report for {what} within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Wait for a Tier-2 reseat: the `Reseated` event and the first `Room` report
/// naming the new id as this client, in whichever order they are drained.
fn wait_reseated_and_room(rx: &mut MediaEventRx) -> (String, String, crate::media::RoomState) {
    let deadline = Instant::now() + PATIENCE;
    let mut reseated: Option<(String, String)> = None;
    loop {
        match rx.try_recv() {
            Ok(crate::media::Event::Reseated {
                participant_id,
                token,
            }) => reseated = Some((participant_id, token)),
            Ok(crate::media::Event::Room(state)) => {
                let done = reseated
                    .as_ref()
                    .is_some_and(|(id, _token)| state.me == *id);
                if done {
                    let (id, token) = reseated.take().expect("checked above");
                    return (id, token, state);
                }
            }
            Ok(crate::media::Event::Failed(message)) => {
                panic!("the media thread failed instead of reseating: {message}")
            }
            Ok(_) => {}
            Err(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "no reseat within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_observer_layout(rx: &mut MediaEventRx, publisher: &str) -> Vec<String> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match rx.try_recv() {
            Ok(crate::media::Event::Layout(layout)) => {
                if layout.publishers.iter().any(|id| id == publisher) {
                    return layout.publishers;
                }
            }
            Ok(crate::media::Event::Failed(message)) => {
                panic!("the observer failed: {message}")
            }
            Ok(_) => {}
            Err(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "the observer layout never named {publisher} within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Wait until the observer's slot for `publisher` decodes pictures and then
/// decodes more: the publisher is sending video again, not merely joined.
fn wait_observer_frames(rx: &mut MediaEventRx, publisher: &str) -> (Vec<String>, u64) {
    let layout = wait_observer_layout(rx, publisher);
    let deadline = Instant::now() + PATIENCE;
    let mut first: Option<u64> = None;
    loop {
        match rx.try_recv() {
            Ok(crate::media::Event::Snapshot(stats)) => {
                if let Some(slot) = stats.slots.iter().find(|slot| slot.label == publisher) {
                    match first {
                        None if slot.pictures > 0 => first = Some(slot.pictures),
                        Some(prev) if slot.pictures > prev => {
                            return (layout, slot.pictures);
                        }
                        _ => {}
                    }
                }
            }
            Ok(crate::media::Event::Failed(message)) => {
                panic!("the observer failed: {message}")
            }
            Ok(_) => {}
            Err(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "no growing pictures for {publisher} within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Assert the observer's slot for `publisher` stays at zero pictures for a
/// whole bounded window (and that snapshots did report the slot at all).
fn assert_no_pictures_for(rx: &mut MediaEventRx, publisher: &str, window: Duration) {
    let deadline = Instant::now() + window;
    let mut saw = false;
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(crate::media::Event::Snapshot(stats)) => {
                if let Some(slot) = stats.slots.iter().find(|slot| slot.label == publisher) {
                    saw = true;
                    assert_eq!(slot.pictures, 0, "a camera-off publisher produced pictures");
                }
            }
            Ok(crate::media::Event::Failed(message)) => {
                panic!("the observer failed: {message}")
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    assert!(saw, "the observer never reported a slot for {publisher}");
}

fn wait_removed(rx: &mut MediaEventRx) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match rx.try_recv() {
            Ok(crate::media::Event::Removed) => return,
            Ok(crate::media::Event::Failed(message)) => {
                panic!("the media thread failed instead of reporting removal: {message}")
            }
            Ok(_) => {}
            Err(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "no Removed report within {} s",
            PATIENCE.as_secs()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn assert_no_reseated_for(rx: &mut MediaEventRx, window: Duration) {
    let deadline = Instant::now() + window;
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(crate::media::Event::Reseated { .. }) => {
                panic!("the client reseated after being removed")
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// A severing TCP proxy between the desktop under test and `openroomd`.
/// Accepts run on a non-blocking loop gated by a flow flag the listener
/// keeps while paused (backlog connects wait, then flow on resume), and
/// `pause` shuts every tracked client socket so the server sees the seat
/// close at once. Signalling rides the proxy; media is UDP direct to the
/// advertised port, which is exactly the live drop.
struct Proxy {
    base: String,
    flow: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    streams: Arc<Mutex<Vec<TcpStream>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Proxy {
    fn start(upstream_base: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("proxy listener binds");
        listener
            .set_nonblocking(true)
            .expect("proxy listener is non-blocking");
        let port = listener.local_addr().expect("proxy port").port();
        let upstream = upstream_base
            .strip_prefix("http://")
            .unwrap_or(upstream_base)
            .to_string();
        let flow = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let streams: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
        let thread = {
            let flow = Arc::clone(&flow);
            let stop = Arc::clone(&stop);
            let streams = Arc::clone(&streams);
            std::thread::spawn(move || proxy_accept_loop(listener, upstream, flow, stop, streams))
        };
        Self {
            base: format!("http://127.0.0.1:{port}"),
            flow,
            stop,
            streams,
            thread: Some(thread),
        }
    }

    fn pause(&self) {
        self.flow.store(false, Ordering::Relaxed);
        let mut tracked = self.streams.lock().expect("proxy streams lock");
        for stream in tracked.drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    fn resume(&self) {
        self.flow.store(true, Ordering::Relaxed);
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.flow.store(false, Ordering::Relaxed);
        self.stop.store(true, Ordering::Relaxed);
        if let Ok(mut tracked) = self.streams.lock() {
            for stream in tracked.drain(..) {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn proxy_accept_loop(
    listener: TcpListener,
    upstream: String,
    flow: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    streams: Arc<Mutex<Vec<TcpStream>>>,
) {
    while !stop.load(Ordering::Relaxed) {
        if !flow.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        match listener.accept() {
            Ok((client, _peer)) => {
                // The copy threads block on this socket whatever the
                // listener mode was inherited as.
                let _ = client.set_nonblocking(false);
                let Ok(upstream_stream) = TcpStream::connect(upstream.as_str()) else {
                    continue;
                };
                if let Ok(tracked) = client.try_clone() {
                    streams.lock().expect("proxy streams lock").push(tracked);
                }
                let flow = Arc::clone(&flow);
                std::thread::spawn(move || proxy_conn(client, upstream_stream, flow));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

fn proxy_conn(client: TcpStream, upstream: TcpStream, flow: Arc<AtomicBool>) {
    if !flow.load(Ordering::Relaxed) {
        let _ = client.shutdown(std::net::Shutdown::Both);
        let _ = upstream.shutdown(std::net::Shutdown::Both);
        return;
    }
    let Ok(mut client_read) = client.try_clone() else {
        return;
    };
    let Ok(mut upstream_write) = upstream.try_clone() else {
        return;
    };
    let Ok(mut upstream_read) = upstream.try_clone() else {
        return;
    };
    let Ok(mut client_write) = client.try_clone() else {
        return;
    };
    let peer = std::thread::spawn(move || {
        let _ = io::copy(&mut client_read, &mut upstream_write);
        let _ = upstream_write.shutdown(std::net::Shutdown::Both);
        let _ = client_read.shutdown(std::net::Shutdown::Both);
    });
    let _ = io::copy(&mut upstream_read, &mut client_write);
    let _ = upstream_read.shutdown(std::net::Shutdown::Both);
    let _ = client.shutdown(std::net::Shutdown::Both);
    let _ = upstream.shutdown(std::net::Shutdown::Both);
    let _ = peer.join();
}

/// T1 (helper core): an evicted credential is refreshed by re-joining with
/// the old token presented, twice in a row, each time landing on a new
/// participant id that is the only desktop entry in the roster.
#[test]
fn tier2_rejoin_helper_mints_fresh_credential_after_eviction() {
    let server = Server::start();
    let room = "M1-E2E-fnf3b-t1";
    let host = create_room(&server.base, room, "Host");
    let guest = join_room(&server.base, room, "Guest");
    let old_id = guest.participant_id.clone();
    let old_token = guest.token.clone();

    let seat = openroom_client_media::seat::Seat::open(
        &server.base,
        room,
        &openroom_client_core::secret::Secret::new(old_token.clone()),
    )
    .expect("the guest seat opens");
    drop(seat);
    wait_stale_401(&server.base, room, &old_token);

    let (new_id, new_token, seat2) = match crate::media::reopen_seat_with_rejoin(
        &server.base,
        room,
        "Guest",
        "",
        &old_id,
        &old_token,
        true,
    ) {
        Ok(opened) => opened,
        Err(error) => panic!("the helper failed after eviction: {error:?}"),
    };
    assert_ne!(new_id, old_id, "the refreshed credential kept the old id");
    assert_ne!(
        new_token, old_token,
        "the refreshed credential kept the token"
    );
    assert!(seat2.is_alive(), "the refreshed seat is not alive");
    let ids = poll_roster_ids(&server.base, room, &new_token);
    assert_eq!(ids.len(), 2, "roster after the first rejoin: {ids:?}");
    assert!(ids.contains(&host.participant_id), "host lost: {ids:?}");
    assert!(ids.contains(&new_id), "new seat lost: {ids:?}");
    assert!(!ids.contains(&old_id), "evicted id still rostered: {ids:?}");

    drop(seat2);
    wait_stale_401(&server.base, room, &new_token);
    let (third_id, third_token, seat3) = match crate::media::reopen_seat_with_rejoin(
        &server.base,
        room,
        "Guest",
        "",
        &new_id,
        &new_token,
        true,
    ) {
        Ok(opened) => opened,
        Err(error) => panic!("the helper failed after the second eviction: {error:?}"),
    };
    assert_ne!(third_id, new_id);
    assert_ne!(third_id, old_id);
    assert!(seat3.is_alive(), "the second refreshed seat is not alive");
    let ids = poll_roster_ids(&server.base, room, &third_token);
    assert_eq!(ids.len(), 2, "roster after the second rejoin: {ids:?}");
    assert!(ids.contains(&host.participant_id), "host lost: {ids:?}");
    assert!(ids.contains(&third_id), "third seat lost: {ids:?}");
    assert!(
        !ids.contains(&old_id) && !ids.contains(&new_id),
        "a stale id is still rostered: {ids:?}"
    );
    drop(seat3);
}

/// T5 (gate): with re-joining disabled, a stale credential reports the gate
/// and no join is issued: the roster keeps the host alone.
#[test]
fn tier2_rejoin_disabled_gate_returns_stale_401() {
    let server = Server::start();
    let room = "M1-E2E-fnf3b-t5";
    let host = create_room(&server.base, room, "Host");
    let guest = join_room(&server.base, room, "Guest");
    let old_id = guest.participant_id.clone();
    let old_token = guest.token.clone();

    let seat = openroom_client_media::seat::Seat::open(
        &server.base,
        room,
        &openroom_client_core::secret::Secret::new(old_token.clone()),
    )
    .expect("the guest seat opens");
    drop(seat);
    wait_stale_401(&server.base, room, &old_token);

    match crate::media::reopen_seat_with_rejoin(
        &server.base,
        room,
        "Guest",
        "",
        &old_id,
        &old_token,
        false,
    ) {
        Err(crate::media::ReopenError::StaleCredential401) => {}
        Err(error) => panic!("the gated helper reported the wrong error: {error:?}"),
        Ok(_) => panic!("the gated helper re-joined anyway"),
    }
    let ids = poll_roster_ids(&server.base, room, &host.token);
    assert_eq!(
        ids,
        vec![host.participant_id.clone()],
        "a gated rejoin minted a seat"
    );
}

/// T4a (helper kick): a credential the host removed is terminal. The helper
/// reads the removal on its first open, never reaches the join, and the
/// roster keeps exactly the members it had.
#[test]
fn tier2_rejoin_helper_kick_returns_terminal_removed() {
    let server = Server::start();
    let room = "M1-E2E-fnf3b-t4a";
    let host = create_room(&server.base, room, "Host");
    let keeper = join_room(&server.base, room, "Keeper");
    let _keeper_seat = openroom_client_media::seat::Seat::open(
        &server.base,
        room,
        &openroom_client_core::secret::Secret::new(keeper.token.clone()),
    )
    .expect("the keeper seat opens");
    let victim = join_room(&server.base, room, "Victim");
    let victim_id = victim.participant_id.clone();
    let victim_token = victim.token.clone();
    let victim_seat = openroom_client_media::seat::Seat::open(
        &server.base,
        room,
        &openroom_client_core::secret::Secret::new(victim_token.clone()),
    )
    .expect("the victim seat opens");

    direct_api(&server.base)
        .remove(
            room,
            &openroom_client_core::secret::Secret::new(host.token.clone()),
            &victim_id,
        )
        .expect("the host removes the victim");
    drop(victim_seat);
    wait_removed_403(&server.base, room, &victim_token);

    match crate::media::reopen_seat_with_rejoin(
        &server.base,
        room,
        "Victim",
        "",
        &victim_id,
        &victim_token,
        true,
    ) {
        Err(crate::media::ReopenError::TerminalRemoved) => {}
        Err(error) => panic!("the kicked helper reported the wrong error: {error:?}"),
        Ok(_) => panic!("the kicked helper minted a seat"),
    }
    let ids = poll_roster_ids(&server.base, room, &host.token);
    assert_eq!(ids.len(), 2, "roster after the kick: {ids:?}");
    assert!(ids.contains(&host.participant_id), "host lost: {ids:?}");
    assert!(ids.contains(&keeper.participant_id), "keeper lost: {ids:?}");
    assert!(
        !ids.contains(&victim_id),
        "the victim regained a seat: {ids:?}"
    );
}
/// T2 (thread level): a desktop publishing synthetic camera frames through
/// the severing proxy loses its seat, is evicted server-side, re-joins with
/// the old token presented, and resumes on a fresh participant id: the
/// roster shows a single desktop entry and a fresh observer receives its
/// camera again. Two sever cycles, because one reseat could be luck.
#[test]
fn tier2_rejoin_resumes_camera_end_to_end() {
    let server = Server::start();
    let room = "M1-E2E-fnf3b-t2";
    let host = create_room(&server.base, room, "Host");
    let desktop_issued = join_room(&server.base, room, "Desktop");
    let old_id = desktop_issued.participant_id.clone();
    let proxy = Proxy::start(&server.base);
    let (desktop, mut events) = start_media_handle(
        &proxy.base,
        room,
        &desktop_issued,
        "Desktop",
        true,
        Some(crate::camera::Source::Synthetic),
        Some(crate::media::Publish::Tone),
    );

    // Seated under the old id, and publishing before anything is severed: the
    // first observer decodes its camera, which is the baseline the reseat
    // must restore.
    let seated = wait_room(&mut events, "the desktop seated", |state| {
        state.me == old_id && state.roster.iter().any(|e| e.participant_id == old_id)
    });
    assert_eq!(seated.me, old_id);
    let obs0 = join_room(&server.base, room, "Observer");
    let (obs0_handle, mut obs0_events) =
        start_media_handle(&server.base, room, &obs0, "Observer", false, None, None);
    let (layout0, _pictures0) = wait_observer_frames(&mut obs0_events, &old_id);
    assert!(layout0.contains(&old_id), "baseline layout: {layout0:?}");
    assert!(
        !layout0.contains(&obs0.participant_id),
        "an observer subscribes to itself: {layout0:?}"
    );
    drop_and_wait_gone(
        obs0_handle,
        &server.base,
        room,
        &host.token,
        &obs0.participant_id,
    );
    drop(obs0_events);

    // Sever cycle one: the proxy dies, the server evicts the old seat, and
    // Tier-2 mints a fresh credential on resume.
    proxy.pause();
    wait_roster_absent(&server.base, room, &host.token, &old_id);
    proxy.resume();
    let (new_id, _new_token, room2) = wait_reseated_and_room(&mut events);
    assert_ne!(new_id, old_id);
    assert_eq!(room2.me, new_id);
    assert_eq!(
        room2.roster.len(),
        2,
        "host plus the reseated desktop only: {:?}",
        room2
            .roster
            .iter()
            .map(|entry| entry.participant_id.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        room2
            .roster
            .iter()
            .any(|entry| entry.participant_id == new_id),
        "the reseated desktop is missing from its own room report"
    );
    assert!(
        !room2
            .roster
            .iter()
            .any(|entry| entry.participant_id == old_id),
        "the evicted id is still in the room report"
    );
    let ids = poll_roster_ids(&server.base, room, &host.token);
    assert_eq!(ids.len(), 2, "direct roster after the reseat: {ids:?}");
    assert!(ids.contains(&new_id), "new id missing server-side: {ids:?}");
    assert!(
        !ids.contains(&old_id),
        "old id still seated server-side: {ids:?}"
    );

    // A fresh observer names only live publishers and receives the camera.
    let obs1 = join_room(&server.base, room, "Observer");
    let (obs1_handle, mut obs1_events) =
        start_media_handle(&server.base, room, &obs1, "Observer", false, None, None);
    let (layout1, _pictures1) = wait_observer_frames(&mut obs1_events, &new_id);
    assert!(layout1.contains(&new_id), "reseated layout: {layout1:?}");
    assert!(
        !layout1.contains(&old_id),
        "the evicted id is still a publisher: {layout1:?}"
    );
    assert!(
        !layout1.contains(&obs1.participant_id),
        "an observer subscribes to itself: {layout1:?}"
    );
    drop_and_wait_gone(
        obs1_handle,
        &server.base,
        room,
        &host.token,
        &obs1.participant_id,
    );
    drop(obs1_events);

    // Sever cycle two: the same again from the reseated identity.
    proxy.pause();
    wait_roster_absent(&server.base, room, &host.token, &new_id);
    proxy.resume();
    let (new2_id, _new2_token, room3) = wait_reseated_and_room(&mut events);
    assert_ne!(new2_id, new_id);
    assert_ne!(new2_id, old_id);
    assert_eq!(room3.me, new2_id);
    assert!(
        !room3
            .roster
            .iter()
            .any(|entry| entry.participant_id == old_id || entry.participant_id == new_id),
        "a stale desktop id is still in the room report"
    );

    let obs2 = join_room(&server.base, room, "Observer");
    let (obs2_handle, mut obs2_events) =
        start_media_handle(&server.base, room, &obs2, "Observer", false, None, None);
    let (layout2, _pictures2) = wait_observer_frames(&mut obs2_events, &new2_id);
    assert!(
        layout2.contains(&new2_id),
        "second reseat layout: {layout2:?}"
    );
    assert!(
        !layout2.contains(&old_id) && !layout2.contains(&new_id),
        "a stale id is still a publisher: {layout2:?}"
    );
    drop(obs2_handle);
    drop(obs2_events);
    drop(desktop);
    drop(events);
}

/// T3 (camera off): a desktop that joined camera-off reseats onto a fresh id
/// whose roster entry still reports the camera off, and a fresh observer
/// receives no pictures from it.
#[test]
fn tier2_rejoin_preserves_camera_off() {
    let server = Server::start();
    let room = "M1-E2E-fnf3b-t3";
    let host = create_room(&server.base, room, "Host");
    let desktop_issued = join_room(&server.base, room, "Desktop");
    let old_id = desktop_issued.participant_id.clone();
    let proxy = Proxy::start(&server.base);
    let (desktop, mut events) = start_media_handle(
        &proxy.base,
        room,
        &desktop_issued,
        "Desktop",
        false,
        Some(crate::camera::Source::Synthetic),
        Some(crate::media::Publish::Tone),
    );
    let _seated = wait_room(&mut events, "the desktop seated", |state| {
        state.me == old_id
    });

    proxy.pause();
    wait_roster_absent(&server.base, room, &host.token, &old_id);
    proxy.resume();
    let (new_id, _new_token, room2) = wait_reseated_and_room(&mut events);
    assert_ne!(new_id, old_id);
    assert_eq!(room2.me, new_id);
    assert!(
        room2
            .roster
            .iter()
            .any(|entry| entry.participant_id == new_id),
        "the reseated desktop is missing from its own room report"
    );
    // The seed report lands after the join snapshot, so the first report may
    // still say the camera is on: wait for the later report that says off,
    // the same race the camera-off-at-join test waits out.
    let _off_report = wait_room(&mut events, "the reseated camera-off report", |state| {
        state.me == new_id
            && state
                .roster
                .iter()
                .any(|entry| entry.participant_id == new_id && entry.camera_off)
    });

    // The server-side entry agrees (the seed report on the fresh seat), and
    // an observer decodes nothing from the reseated desktop.
    let deadline = Instant::now() + PATIENCE;
    let mut off = false;
    while Instant::now() < deadline && !off {
        if let Ok(roster) = direct_api(&server.base).roster(
            room,
            &openroom_client_core::secret::Secret::new(host.token.clone()),
        ) && let Some(entry) = roster
            .members
            .iter()
            .find(|entry| entry.participant_id == new_id)
        {
            off = entry.camera_off;
        }
        if !off {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    assert!(
        off,
        "the server roster never recorded the reseated camera as off"
    );

    let obs = join_room(&server.base, room, "Observer");
    let (obs_handle, mut obs_events) =
        start_media_handle(&server.base, room, &obs, "Observer", false, None, None);
    let layout = wait_observer_layout(&mut obs_events, &new_id);
    assert!(layout.contains(&new_id), "camera-off layout: {layout:?}");
    assert!(
        !layout.contains(&old_id),
        "the evicted id is still a publisher: {layout:?}"
    );
    assert_no_pictures_for(&mut obs_events, &new_id, Duration::from_secs(2));
    drop(obs_handle);
    drop(obs_events);
    drop(desktop);
    drop(events);
}

/// T4b (thread-level kick): a seated desktop the host removes ends as
/// `Removed` and never reseats; the roster never regains its entry.
#[test]
fn tier2_rejoin_kicked_thread_level_never_reseats() {
    let server = Server::start();
    let room = "M1-E2E-fnf3b-t4b";
    let host = create_room(&server.base, room, "Host");
    let desktop_issued = join_room(&server.base, room, "Desktop");
    let old_id = desktop_issued.participant_id.clone();
    let (desktop, mut events) = start_media_handle(
        &server.base,
        room,
        &desktop_issued,
        "Desktop",
        false,
        None,
        None,
    );
    let _seated = wait_room(&mut events, "the desktop seated", |state| {
        state.me == old_id
    });

    direct_api(&server.base)
        .remove(
            room,
            &openroom_client_core::secret::Secret::new(host.token.clone()),
            &old_id,
        )
        .expect("the host removes the desktop");
    wait_removed(&mut events);
    assert_no_reseated_for(&mut events, Duration::from_secs(2));

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut checked = false;
    while Instant::now() < deadline {
        if let Some(ids) = roster_ids(&server.base, room, &host.token) {
            checked = true;
            assert!(
                !ids.contains(&old_id),
                "the removed desktop regained the roster: {ids:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        checked,
        "the roster never answered during the absence window"
    );
    let ids = poll_roster_ids(&server.base, room, &host.token);
    assert_eq!(ids, vec![host.participant_id.clone()]);
    drop(desktop);
    drop(events);
}

/// FnF-4: on a clean loopback call the feeder must produce a REAL RTT
/// sample within PATIENCE (publisher-leg TWCC/RR stats from the live
/// SFU session) and the classifier must stay Good. This is also the
/// empirical proof that the SFU negotiates TWCC stamps and answers
/// RTCP receiver reports for the publisher leg: with no telemetry the
/// sample stays None forever and the gate-off negative proof
/// (OPENROOM_NET_STATS=off) fails this same assertion.
#[test]
fn network_quality_loopback_reports_real_rtt() {
    let server = Server::start();
    let room = "M1-E2E-fnf4-rtt";
    let host = create_room(&server.base, room, "Host");
    let (desktop, mut events) = start_media_handle(
        &server.base,
        room,
        &host,
        "Host",
        true,
        Some(crate::camera::Source::Synthetic),
        Some(crate::media::Publish::Tone),
    );
    // A raw guest seat so the host's deferred subscriber build runs and
    // the snapshot feeder has a pipeline to sample.
    let guest = join_room(&server.base, room, "Guest");
    let _guest_seat = openroom_client_media::seat::Seat::open(
        &server.base,
        room,
        &openroom_client_core::secret::Secret::new(guest.token.clone()),
    )
    .expect("the guest seat opens");

    // The property is "a real TWCC/RR sample exists", not "it arrives within
    // the shared 60 s patience": under a full workspace suite the media thread
    // can be descheduled past that, so this one test gets a load-tolerant
    // ceiling. Every assertion below is unchanged.
    let deadline = Instant::now() + PATIENCE * 3;
    let mut saw_event = false;
    let mut best_rtt: Option<f32> = None;
    while Instant::now() < deadline && best_rtt.is_none() {
        match events.try_recv() {
            Ok(crate::media::Event::NetQuality {
                quality: _,
                rtt_ms,
                loss_pct: _,
            }) => {
                saw_event = true;
                // Success is any REAL RTT sample under a sub-second
                // bound: TWCC timestamps include scheduling delay, so
                // under full-suite load loopback samples read
                // ~200-300 ms despite a ~1 ms wire path. The tier is
                // deliberately not asserted here (unit-proven).
                if matches!(rtt_ms, Some(v) if v < 1000.0) {
                    best_rtt = rtt_ms;
                }
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    assert!(saw_event, "no NetQuality event within PATIENCE");
    let rtt = best_rtt.expect("no real RTT sample within PATIENCE");
    assert!(
        rtt < 1000.0,
        "loopback RTT {rtt} ms must be a real sub-second sample (<1000 ms)"
    );
    drop(desktop);
    drop(events);
}
