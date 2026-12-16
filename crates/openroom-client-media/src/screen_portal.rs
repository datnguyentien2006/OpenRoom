//! The XDG Desktop Portal `ScreenCast` session: the handshake that turns "share
//! my screen" into a PipeWire remote the screen leaf can read.
//!
//! On a Wayland or PipeWire desktop there is no in-tree way to grab the display
//! — the compositor owns it. The portal is the front door the compositor offers:
//! you open a session, ask it to select sources — the picker offers whole screen,
//! one monitor or one window, and *which* call draws it is the backend's own
//! business, so nothing here depends on that timing — start it, ask for the
//! PipeWire remote, and it hands back a Unix file descriptor and a node id.
//! [`open_screencast`]
//! drives that sequence over the hand-rolled [`crate::screen_dbus`] client and
//! returns a [`PortalScreen`] that pairs the PipeWire leaf with the bus
//! connection it must not lose.
//!
//! # Why the connection outlives the handshake
//!
//! A portal ScreenCast session is owned by the D-Bus connection that created it:
//! `org.freedesktop.portal.Desktop` tears the session — and the PipeWire stream
//! it is publishing — down when that connection drops. So the [`Connection`] is
//! *not* a scratch object to close after `Start`; it is a field of
//! [`PortalScreen`] that lives exactly as long as the share, and dropping it is
//! the last step of ending the share. `Drop` additionally asks the session to
//! `Close`, so the compositor stops the stream before the PipeWire leaf does.
//!
//! # What is verified, and what is not
//!
//! The wire *shapes* are pinned by the round-trip tests in
//! [`crate::screen_dbus`] and the pure parsers below: the request/response
//! contracts, the `a{sv}` options, and the `a(ua{sv})` stream list are the
//! published interface (xdg-desktop-portal `ScreenCast` v6) and are decoded
//! here with tests that need no bus. **The handshake against a live portal is
//! UNVERIFIED**: this venue has no portal service, no PipeWire daemon and no
//! compositor (see `docs/perf/raw/w2-l8-*`), so this file is compile-checked and
//! exercised only through its pure halves, exactly as `camera_pipewire.rs` is.
//! The device run is `docs/desktop-manual-checklist.md`.
//!
//! This file holds **no `unsafe`**: the socket and the `SCM_RIGHTS` receive live
//! in [`crate::screen_dbus`], and the client-library calls live in
//! [`crate::screen_pipewire`]. It is compiled only for x86_64 Linux with the
//! `screen-portal` feature (`src/lib.rs` refuses the feature by name elsewhere).

use std::time::{Duration, Instant};

use crate::capture::Capture;
use crate::frame::YuvFrame;
use crate::screen_dbus::{Connection, Message, Value};
use crate::screen_pipewire::PipeWireScreen;

/// The portal's well-known bus name and object path; the same two values every
/// portal client uses.
const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

/// The interfaces the handshake speaks: the ScreenCast interface proper, the
/// `Request` interface its signals arrive on, and the `Session` interface whose
/// `Close` ends the share.
const SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";

/// `AvailableSourceTypes.MONITOR` and `.WINDOW`: ask the picker to offer both.
/// Their bitwise union is the `types` option SelectSources takes.
const SOURCE_MONITOR: u32 = 1;
const SOURCE_WINDOW: u32 = 2;

/// `AvailableCursorModes.Embedded`: draw the cursor into the stream, so a
/// recorded share shows where the mouse is. The alternative, `Metadata`, needs
/// the consumer to paint the cursor itself.
const CURSOR_EMBEDDED: u32 = 2;

/// D-Bus message types (`screen_dbus` reads them as `u8`).
const MSG_ERROR: u8 = 3;
const MSG_SIGNAL: u8 = 4;

/// How long the picker may sit unanswered before the share is abandoned. The
/// portal's own dialog has no timeout, so this is the client's bound; it is
/// generous because a person is choosing a window, and the capture thread is
/// the one waiting.
const PICKER_TIMEOUT: Duration = Duration::from_secs(120);

/// The size a stream is assumed to be before its first frame when the portal
/// reports none: the send path's 1080p encode box, the same fallback the
/// synthetic screen uses.
const FALLBACK_WIDTH: u32 = 1920;
const FALLBACK_HEIGHT: u32 = 1080;

/// One PipeWire stream a `Start` produced: the node the portal published, and
/// the two properties the handshake can use before the first frame — its size
/// in the compositor's coordinate space and the source type it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortalStream {
    /// The PipeWire node id the leaf connects its stream to.
    pub node_id: u32,
    /// `(width, height)` in the compositor's coordinate space, when the portal
    /// stated it. A monitor stream may be scaled, so this is a hint for the
    /// pre-frame `dimensions`, not a pixel size.
    pub size: Option<(i32, i32)>,
    /// `AvailableSourceTypes` value: `1` monitor, `2` window, when stated.
    pub source_type: Option<u32>,
}

/// Whether the session bus looks usable. Pure of any connection: it reads
/// `DBUS_SESSION_BUS_ADDRESS` and falls back to the conventional
/// `$XDG_RUNTIME_DIR/bus` socket, so it can gate the Share control before a
/// connection is attempted.
pub fn session_bus_present() -> bool {
    if let Some(addr) = std::env::var_os("DBUS_SESSION_BUS_ADDRESS") {
        let addr = addr.to_string_lossy();
        let addr = addr.trim();
        if !addr.is_empty() {
            return bus_address_is_unix(addr);
        }
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => std::path::Path::new(&dir).join("bus").exists(),
        None => false,
    }
}

/// Whether a `DBUS_SESSION_BUS_ADDRESS` names a `unix:` transport. The address
/// is `;`-separated fallbacks, each `,`-separated `key=value` pairs whose first
/// pair is the transport; only the `unix:` transport can carry the screen share
/// (a `tcp:` address cannot hand out a local file descriptor).
pub fn bus_address_is_unix(addr: &str) -> bool {
    addr.split(';').any(|transport| {
        transport
            .split(',')
            .next()
            .map(|t| t.trim().starts_with("unix:"))
            .unwrap_or(false)
    })
}

/// The `(response, results)` inside a portal `Request.Response` signal, whose
/// body is `(u a{sv})`. `None` for any other message shape.
pub fn response_parts(msg: &Message) -> Option<(u32, &Value)> {
    match (msg.body.first(), msg.body.get(1)) {
        (Some(Value::U32(code)), Some(results)) => Some((*code, results)),
        _ => None,
    }
}

/// The `session_handle` a `CreateSession` response carries.
pub fn parse_session_handle(results: &Value) -> Result<String, String> {
    match dict_get(results, "session_handle").map(unvariant) {
        Some(Value::String(s) | Value::ObjectPath(s)) => Ok(s.clone()),
        Some(_) => Err("the portal's session_handle was not a string".to_string()),
        None => Err("the portal's CreateSession reply carried no session_handle".to_string()),
    }
}

/// The streams a `Start` response carries, in its `a(ua{sv})` `streams` entry.
pub fn parse_streams(results: &Value) -> Result<Vec<PortalStream>, String> {
    let streams = dict_get(results, "streams")
        .map(unvariant)
        .ok_or_else(|| "the portal's Start reply carried no streams".to_string())?;
    let Value::Array(items) = streams else {
        return Err("the portal's streams value was not an array".to_string());
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Value::Struct(fields) = item else {
            return Err("a portal stream was not a (node, properties) struct".to_string());
        };
        let node_id = match fields.first() {
            Some(Value::U32(node)) => *node,
            _ => return Err("a portal stream carried no node id".to_string()),
        };
        let props = fields.get(1);
        let size = props
            .and_then(|p| dict_get(p, "size"))
            .map(unvariant)
            .and_then(|v| match v {
                Value::Struct(wh) => match (wh.first(), wh.get(1)) {
                    (Some(Value::I32(w)), Some(Value::I32(h))) => Some((*w, *h)),
                    _ => None,
                },
                _ => None,
            });
        let source_type = props
            .and_then(|p| dict_get(p, "source_type"))
            .map(unvariant)
            .and_then(|v| match v {
                Value::U32(t) => Some(*t),
                _ => None,
            });
        out.push(PortalStream {
            node_id,
            size,
            source_type,
        });
    }
    Ok(out)
}

/// Look one key up in a decoded `a{sv}` dictionary, returning the (still
/// variant-wrapped) value.
fn dict_get<'a>(dict: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Dict(entries) = dict else {
        return None;
    };
    entries.iter().find_map(|(k, v)| match k {
        Value::String(s) if s == key => Some(v),
        _ => None,
    })
}

/// Unwrap a `v` variant; a value that is not a variant is returned unchanged, so
/// a caller that is not sure whether it was wrapped reads the same either way.
fn unvariant(v: &Value) -> &Value {
    match v {
        Value::Variant(inner) => inner.as_ref(),
        other => other,
    }
}

/// An error message's human text: the body's first string, or a stand-in. The
/// D-Bus error *name* (`ERROR_NAME`) is decoded — the codec keeps it in
/// `Message::interface`, the struct's one slot for the name a message carries —
/// but the sender's message is what is reported: a portal names the failure in
/// words, where the name is a constant this client would only have to map back
/// to a sentence.
fn error_text(msg: &Message) -> String {
    match msg.body.first() {
        Some(Value::String(s)) => s.clone(),
        _ => format!("a portal error ({})", msg.member),
    }
}

/// A unique, path-safe token for a `handle_token`/`session_handle_token`. Object
/// path elements take only `[A-Za-z0-9_]`, which this satisfies; the pid and a
/// counter keep two requests in one process apart.
fn token(kind: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    format!("openroom_{kind}_{}_{n}", std::process::id())
}

/// A portal share: the PipeWire leaf and the bus connection whose life it needs.
///
/// Field order is load-bearing. `leaf` drops first, so the PipeWire stream is
/// disconnected before the session it rode is closed; `conn` drops last, which
/// is what actually ends the portal session. [`Drop`] asks the session to
/// `Close` first, so the compositor stops publishing before the leaf tears down.
pub struct PortalScreen {
    leaf: PipeWireScreen,
    conn: Connection,
    /// The session object path, for the `Close` in `Drop`.
    session: String,
    /// The PipeWire node the portal published, kept for a diagnostic line.
    node_id: u32,
}

impl PortalScreen {
    /// The PipeWire node id this share is reading. For a diagnostic line.
    pub fn node_id(&self) -> u32 {
        self.node_id
    }
}

impl Capture for PortalScreen {
    fn frame(&mut self, now: Duration) -> Option<YuvFrame> {
        self.leaf.frame(now)
    }

    fn dimensions(&self) -> (u32, u32) {
        self.leaf.dimensions()
    }

    fn is_open(&self) -> bool {
        self.leaf.is_open()
    }

    fn set_target_size(&mut self, width: u32, height: u32) {
        self.leaf.set_target_size(width, height);
    }
}

impl Drop for PortalScreen {
    fn drop(&mut self) {
        // Best-effort: the connection teardown below ends the session anyway, so
        // a refused `Close` (a portal that already ended it) changes nothing.
        let _ = self
            .conn
            .call(PORTAL_BUS, &self.session, SESSION_IFACE, "Close", "", &[]);
    }
}

/// Open a ScreenCast through the portal and return the share. Blocking: it
/// drives the compositor's picker and waits for the person to answer, so it must
/// run on the capture thread that will read the frames, never on the UI thread.
pub fn open_screencast() -> Result<PortalScreen, String> {
    let mut conn = Connection::connect_session()?;
    // Route every portal `Response` to this connection *before* the first
    // request: on a fast portal the reply can arrive before the method return.
    conn.add_match(&format!(
        "type='signal',sender='{PORTAL_BUS}',interface='{REQUEST_IFACE}',member='Response'"
    ))?;

    // 1. Create the session. The reply's `session_handle` names everything the
    //    following two calls act on.
    let create = Value::Dict(vec![
        (
            Value::String("handle_token".to_string()),
            Value::Variant(Box::new(Value::String(token("create")))),
        ),
        (
            Value::String("session_handle_token".to_string()),
            Value::Variant(Box::new(Value::String(token("session")))),
        ),
    ]);
    let results = request(&mut conn, "CreateSession", "a{sv}", &[create])?;
    let session = parse_session_handle(&results)?;

    // 2. Ask for monitors and windows. The answer arrives as a `Response` signal
    //    on this connection; whether the backend draws its dialog here or defers
    //    it to `Start` is not this code's business, so it only waits for the
    //    answer.
    let select = Value::Dict(vec![
        (
            Value::String("handle_token".to_string()),
            Value::Variant(Box::new(Value::String(token("select")))),
        ),
        (
            Value::String("types".to_string()),
            Value::Variant(Box::new(Value::U32(SOURCE_MONITOR | SOURCE_WINDOW))),
        ),
        (
            Value::String("multiple".to_string()),
            Value::Variant(Box::new(Value::Bool(false))),
        ),
        (
            Value::String("cursor_mode".to_string()),
            Value::Variant(Box::new(Value::U32(CURSOR_EMBEDDED))),
        ),
    ]);
    request(
        &mut conn,
        "SelectSources",
        "oa{sv}",
        &[Value::ObjectPath(session.clone()), select],
    )?;

    // 3. Start. Its `streams` result is the node the leaf connects to. One
    //    stream, because `multiple` was false.
    let start = Value::Dict(vec![(
        Value::String("handle_token".to_string()),
        Value::Variant(Box::new(Value::String(token("start")))),
    )]);
    let results = request(
        &mut conn,
        "Start",
        "osa{sv}",
        &[
            Value::ObjectPath(session.clone()),
            Value::String(String::new()),
            start,
        ],
    )?;
    let stream = parse_streams(&results)?
        .into_iter()
        .next()
        .ok_or_else(|| "the portal started a session with no streams".to_string())?;

    // 4. The PipeWire remote: one Unix fd to hand the client library. The fd is
    //    duplicated into this process by the bus; PipeWire takes ownership of it
    //    (`pw_context_connect_fd`), so it must not be closed here.
    let reply = conn.call(
        PORTAL_BUS,
        PORTAL_PATH,
        SCREENCAST_IFACE,
        "OpenPipeWireRemote",
        "oa{sv}",
        &[Value::ObjectPath(session.clone()), Value::Dict(Vec::new())],
    )?;
    if reply.msg_type == MSG_ERROR {
        return Err(format!(
            "the portal would not open the PipeWire remote: {}",
            error_text(&reply)
        ));
    }
    let fd = remote_fd(&reply)?;

    let (width, height) = stream
        .size
        .filter(|(w, h)| *w > 0 && *h > 0)
        .map(|(w, h)| (w as u32, h as u32))
        .unwrap_or((FALLBACK_WIDTH, FALLBACK_HEIGHT));
    let leaf = PipeWireScreen::open_from_portal(fd, stream.node_id, width, height)?;

    Ok(PortalScreen {
        leaf,
        conn,
        session,
        node_id: stream.node_id,
    })
}

/// The fd an `OpenPipeWireRemote` reply carried. The `h` in the body is an index
/// into the arrival's fd array; the actual descriptor is in `fds`.
fn remote_fd(reply: &Message) -> Result<std::os::fd::RawFd, String> {
    let index = match reply.body.first() {
        Some(Value::UnixFd(i)) => *i as usize,
        _ => 0,
    };
    reply
        .fds
        .get(index)
        .or_else(|| reply.fds.first())
        .copied()
        .ok_or_else(|| "OpenPipeWireRemote returned no file descriptor".to_string())
}

/// One portal request: the method call, then its `Response` signal. Returns the
/// signal's results on success, and maps the `response` code to a sentence. A
/// cancelled picker (code 1) is an error the caller reports, not a quiet `None`.
fn request(
    conn: &mut Connection,
    method: &str,
    signature: &str,
    body: &[Value],
) -> Result<Value, String> {
    let reply = conn.call(
        PORTAL_BUS,
        PORTAL_PATH,
        SCREENCAST_IFACE,
        method,
        signature,
        body,
    )?;
    if reply.msg_type == MSG_ERROR {
        return Err(format!(
            "the portal refused {method}: {}",
            error_text(&reply)
        ));
    }
    let handle = match reply.body.first() {
        Some(Value::ObjectPath(path)) => path.clone(),
        other => {
            return Err(format!(
                "{method} returned {other:?} rather than a request handle"
            ));
        }
    };
    let started = Instant::now();
    loop {
        // The remaining budget, recomputed each turn: an unrelated signal must
        // not extend the wait past the deadline.
        let left = PICKER_TIMEOUT
            .checked_sub(started.elapsed())
            .ok_or_else(|| format!("the portal did not answer {method} in time"))?;
        match conn.next_message(left)? {
            None => return Err(format!("the portal did not answer {method} in time")),
            Some(msg) => {
                if msg.msg_type == MSG_SIGNAL && msg.path == handle && msg.member == "Response" {
                    let (code, results) = response_parts(&msg)
                        .ok_or_else(|| format!("{method}'s response was malformed"))?;
                    return match code {
                        0 => Ok(results.clone()),
                        1 => Err("the screen-share request was cancelled".to_string()),
                        other => Err(format!("the screen-share request ended with code {other}")),
                    };
                }
                // Anything else (another request's signal, a property change) is
                // not this request's answer; keep waiting.
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message with just the fields a parser reads, so a test states only what
    /// it is about.
    fn msg(msg_type: u8, path: &str, member: &str, body: Vec<Value>) -> Message {
        Message {
            msg_type,
            serial: 1,
            reply_serial: 0,
            sender: PORTAL_BUS.to_string(),
            destination: String::new(),
            path: path.to_string(),
            interface: REQUEST_IFACE.to_string(),
            member: member.to_string(),
            signature: String::new(),
            body,
            fds: Vec::new(),
        }
    }

    fn vstr(s: &str) -> Value {
        Value::Variant(Box::new(Value::String(s.to_string())))
    }

    #[test]
    fn a_unix_session_address_is_accepted_and_a_tcp_one_is_not() {
        assert!(bus_address_is_unix("unix:path=/run/user/1000/bus"));
        assert!(bus_address_is_unix(
            "unix:abstract=/tmp/dbus-Ab3,guid=deadbeef"
        ));
        assert!(!bus_address_is_unix("tcp:host=localhost,port=1234"));
        assert!(!bus_address_is_unix(""));
        // `;`-separated fallbacks: the first that is a unix transport wins.
        assert!(bus_address_is_unix(
            "tcp:host=localhost,port=1;unix:path=/run/user/1000/bus"
        ));
    }

    #[test]
    fn a_response_signal_yields_its_code_and_results() {
        let results = Value::Dict(vec![(
            Value::String("session_handle".to_string()),
            vstr("/org/freedesktop/portal/desktop/session/1_9/or_session_1_0"),
        )]);
        let m = msg(
            MSG_SIGNAL,
            "/org/freedesktop/portal/desktop/request/1_9/openroom_create_1_0",
            "Response",
            vec![Value::U32(0), results],
        );
        let (code, got) = response_parts(&m).expect("a response");
        assert_eq!(code, 0);
        assert_eq!(
            parse_session_handle(got).unwrap(),
            "/org/freedesktop/portal/desktop/session/1_9/or_session_1_0"
        );
        // A message that is not a `(u a{sv})` response yields nothing.
        assert!(response_parts(&msg(MSG_SIGNAL, "/p", "Response", vec![])).is_none());
    }

    #[test]
    fn a_cancelled_picker_is_code_one() {
        let m = msg(
            MSG_SIGNAL,
            "/org/freedesktop/portal/desktop/request/1_9/openroom_start_1_2",
            "Response",
            vec![Value::U32(1), Value::Dict(Vec::new())],
        );
        let (code, _) = response_parts(&m).unwrap();
        assert_eq!(code, 1);
    }

    #[test]
    fn a_start_result_decodes_its_node_size_and_source_type() {
        // `streams` is `a(ua{sv})`: one struct of (node, {size:(ii), source_type:u}).
        let props = Value::Dict(vec![
            (
                Value::String("size".to_string()),
                Value::Variant(Box::new(Value::Struct(vec![
                    Value::I32(2560),
                    Value::I32(1600),
                ]))),
            ),
            (
                Value::String("source_type".to_string()),
                Value::Variant(Box::new(Value::U32(SOURCE_MONITOR))),
            ),
        ]);
        let results = Value::Dict(vec![(
            Value::String("streams".to_string()),
            Value::Variant(Box::new(Value::Array(vec![Value::Struct(vec![
                Value::U32(47),
                props,
            ])]))),
        )]);
        let streams = parse_streams(&results).expect("one stream");
        assert_eq!(
            streams,
            vec![PortalStream {
                node_id: 47,
                size: Some((2560, 1600)),
                source_type: Some(SOURCE_MONITOR),
            }]
        );

        // A window stream may omit `size`; the node is still read and the size is
        // the fallback the caller applies.
        let bare = Value::Dict(vec![(
            Value::String("streams".to_string()),
            Value::Variant(Box::new(Value::Array(vec![Value::Struct(vec![
                Value::U32(9),
                Value::Dict(Vec::new()),
            ])]))),
        )]);
        assert_eq!(
            parse_streams(&bare).unwrap(),
            vec![PortalStream {
                node_id: 9,
                size: None,
                source_type: None,
            }]
        );
    }

    #[test]
    fn a_malformed_stream_list_is_an_error_not_a_panic() {
        // No `streams` key at all.
        assert!(parse_streams(&Value::Dict(Vec::new())).is_err());
        // `streams` present but not an array.
        let not_array = Value::Dict(vec![(
            Value::String("streams".to_string()),
            Value::Variant(Box::new(Value::U32(3))),
        )]);
        assert!(parse_streams(&not_array).is_err());
        // An element that is not a struct.
        let bad_element = Value::Dict(vec![(
            Value::String("streams".to_string()),
            Value::Variant(Box::new(Value::Array(vec![Value::U32(1)]))),
        )]);
        assert!(parse_streams(&bad_element).is_err());
    }

    #[test]
    fn a_variant_is_unwrapped_idempotently() {
        let plain = Value::String("x".to_string());
        let wrapped = Value::Variant(Box::new(plain.clone()));
        assert_eq!(unvariant(&plain), &plain);
        assert_eq!(unvariant(&wrapped), &plain);
    }

    #[test]
    fn a_missing_session_handle_is_an_error() {
        assert!(parse_session_handle(&Value::Dict(Vec::new())).is_err());
    }

    #[test]
    fn the_pipewire_remote_fd_is_read_from_the_arrival() {
        // The body's `h` is an index; the descriptor is in `fds`.
        let mut m = msg(2, PORTAL_PATH, "OpenPipeWireRemote", vec![Value::UnixFd(1)]);
        m.fds = vec![10, 11];
        assert_eq!(remote_fd(&m).unwrap(), 11);
        // No fds at all is an error, not a panic.
        let empty = msg(2, PORTAL_PATH, "OpenPipeWireRemote", vec![]);
        assert!(remote_fd(&empty).is_err());
    }
}
