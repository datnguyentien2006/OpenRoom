//! One flow, end to end: a real `zoomd`, the real HTTP client, two real people.
//!
//! Every other test in this crate talks to a fabricated answer. That is the
//! right shape for a screen, and it proves nothing about whether the app and the
//! server agree — the join form could validate perfectly and still be talking a
//! dialect the server does not speak.
//!
//! So this test starts the actual `zoomd` binary with a configuration of its
//! own, on ports the OS picked, and drives the app's own signalling worker
//! (`net::Handle`) against it: `GET /api/mode`, `POST /api/rooms`, then a second
//! client joining that room. The last step hands the server's real answer to the
//! real model and checks that the host lands on the share screen with the room
//! code the server issued.
//!
//! Why the server is a process and not a crate: the layering test forbids
//! `zoom-desktop` from depending on `zoom-http`, and rightly — the app must not
//! be able to reach into the server's internals. A subprocess is the honest
//! boundary, and it is also what the product ships.
//!
//! The binary is found next to the test binary (`cargo test --workspace` builds
//! it). If it is missing, this test fails and says how to build it: an e2e that
//! silently skips is worse than no e2e.

use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use zoom_proto::api::{CreateRoom, JoinRoom};

use crate::app::{self, Message};
use crate::net::{Command, Event, Handle};
use crate::screens::Screen;

/// The room the two clients meet in. Legal under the documented policy
/// (4..64 printable characters) so the server's own validation is exercised
/// rather than bypassed.
const ROOM: &str = "M1-E2E-meeting";
/// How long any single answer may take before the test calls it a hang. The
/// worker has a 10 s transport timeout of its own, so this is generous.
const PATIENCE: Duration = Duration::from_secs(20);

/// A `zoomd` process with its own config, killed when the test ends.
struct Server {
    child: Child,
    base: String,
    dir: PathBuf,
}

impl Server {
    fn start() -> Self {
        // One temp directory per server: the tests run in parallel threads, and a
        // shared directory would have two `zoomd.toml` files racing under one
        // path and one `Drop` deleting the other test's files.
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zr-e2e-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp directory for the e2e server");
        // The static shell is not part of this flow, but zoomd checks the
        // directory at start; an empty one is a valid deployment with no web
        // client, which is exactly what a desktop-only test wants.
        let web = dir.join("web");
        std::fs::create_dir_all(&web).expect("web dir");
        std::fs::write(web.join("index.html"), "<!doctype html><title>e2e</title>")
            .expect("a placeholder index");

        let http = free_tcp_port();
        let media = free_udp_port();
        let config = config_text(http, media, &web);
        let cfg_path = dir.join("zoomd.toml");
        std::fs::write(&cfg_path, config).expect("write the e2e config");

        let binary = zoomd_binary();
        let child = Process::new(&binary)
            .arg(&cfg_path)
            .current_dir(&dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| {
                panic!(
                    "cannot start {}: {e}\nbuild it with `cargo build -p zoomd`",
                    binary.display()
                )
            });

        let base = format!("http://127.0.0.1:{http}");
        let server = Self { child, base, dir };
        server.wait_until_listening(http);
        server
    }

    fn wait_until_listening(&self, port: u16) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("zoomd did not listen on 127.0.0.1:{port} within 20 s");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The deployed example config, with this run's ports and directories. Editing
/// the example rather than writing a second config from scratch keeps the test
/// honest about what a real deployment looks like: if a new required key
/// appears there, this test keeps passing only because the example has it.
fn config_text(http: u16, media: u16, web: &Path) -> String {
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../zoomd.toml.example")
        .canonicalize()
        .expect("zoomd.toml.example at the repository root");
    let raw = std::fs::read_to_string(&example).expect("read zoomd.toml.example");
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

/// The `zoomd` that `cargo test --workspace` built: the test binary lives under
/// the same target directory, so one of its ancestors contains it.
fn zoomd_binary() -> PathBuf {
    let mut dir = std::env::current_exe().expect("the test binary's own path");
    for _ in 0..8 {
        dir = dir.parent().expect("a parent directory").to_path_buf();
        for name in ["zoomd", "zoomd.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!(
        "no `zoomd` binary near {}; build it with `cargo build -p zoomd`",
        std::env::current_exe().expect("test binary").display()
    );
}

fn free_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("a free TCP port")
        .local_addr()
        .expect("the bound address")
        .port()
}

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
    host.send(Command::Create(CreateRoom {
        room_id: ROOM.to_string(),
        display_name: "Host".to_string(),
        passcode: String::new(),
        mute_mode: None,
    }));
    let issued = match answer(&mut host_events, "the created room") {
        Event::Created(Ok(issued)) => issued,
        Event::Created(Err(error)) => panic!("POST /api/rooms failed: {error}"),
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
        room_id: ROOM.to_string(),
        body: JoinRoom {
            display_name: "Guest".to_string(),
            passcode: String::new(),
            token: None,
        },
    });
    let joined = match answer(&mut guest_events, "the joined room") {
        Event::Joined(Ok(issued)) => issued,
        Event::Joined(Err(error)) => panic!("POST /api/rooms/{ROOM}/join failed: {error}"),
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
    let _ = app::update(&mut model, Message::Net(Event::Created(Ok(issued.clone()))));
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
    host.send(Command::Create(CreateRoom {
        room_id: "M1-E2E-locked".to_string(),
        display_name: "Host".to_string(),
        passcode: "s3cret".to_string(),
        mute_mode: None,
    }));
    let _ = answer(&mut host_events, "the locked room");
    guest.send(Command::Join {
        room_id: "M1-E2E-locked".to_string(),
        body: JoinRoom {
            display_name: "Guest".to_string(),
            passcode: "wrong".to_string(),
            token: None,
        },
    });
    match answer(&mut guest_events, "the refused join") {
        Event::Joined(Err(_)) => {}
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
    host.send(Command::Create(CreateRoom {
        room_id: "M1-E2E-solo".to_string(),
        display_name: "Host".to_string(),
        passcode: String::new(),
        mute_mode: None,
    }));
    let issued = match answer(&mut host_net, "the created room") {
        Event::Created(Ok(issued)) => issued,
        Event::Created(Err(error)) => panic!("POST /api/rooms failed: {error}"),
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
            token: zoom_client_core::secret::Secret::new(issued.token.clone()),
            cam: false,
            initial_mic_muted: false,
            mic_device: zoom_client_media::device_select::DeviceSelection::Default,
            speaker_device: zoom_client_media::device_select::DeviceSelection::Default,
            camera_device: zoom_client_media::device_select::DeviceSelection::Default,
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
        room_id: issued.room_id.clone(),
        body: JoinRoom {
            display_name: "Guest".to_string(),
            passcode: String::new(),
            token: None,
        },
    });
    let joined = match answer(&mut guest_events, "the guest's join") {
        Event::Joined(Ok(joined)) => joined,
        Event::Joined(Err(error)) => panic!("the guest could not join the host's room: {error}"),
        other => panic!("the guest's worker answered the wrong call: {other:?}"),
    };
    // `POST /join` mints the ticket; the seat is the socket that puts the guest in
    // the room's presence. Without it the host's roster never changes and the
    // deferred build is never asked for.
    let _guest_seat = zoom_client_media::seat::Seat::open(
        &server.base,
        &issued.room_id,
        &zoom_client_core::secret::Secret::new(joined.token.clone()),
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
    host.send(Command::Create(CreateRoom {
        room_id: "M1-E2E-camoff".to_string(),
        display_name: "Host".to_string(),
        passcode: String::new(),
        mute_mode: None,
    }));
    let issued = match answer(&mut host_net, "the created room") {
        Event::Created(Ok(issued)) => issued,
        Event::Created(Err(error)) => panic!("POST /api/rooms failed: {error}"),
        other => panic!("the worker answered the wrong call: {other:?}"),
    };

    // `cam: false` with the default device selection: a bench with no camera
    // opens none, so the client reports the camera off.
    let media = crate::media::Handle::start(
        crate::media::Start {
            base: server.base.clone(),
            room: issued.room_id.clone(),
            me: issued.participant_id.clone(),
            token: zoom_client_core::secret::Secret::new(issued.token.clone()),
            cam: false,
            initial_mic_muted: false,
            mic_device: zoom_client_media::device_select::DeviceSelection::Default,
            speaker_device: zoom_client_media::device_select::DeviceSelection::Default,
            camera_device: zoom_client_media::device_select::DeviceSelection::Default,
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
