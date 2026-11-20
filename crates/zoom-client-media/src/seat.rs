//! The room socket: what turns a joined credential into a seated member.
//!
//! `POST /api/rooms/{id}/join` mints a *ticket*. The participant exists only
//! once the meeting socket attaches: the upgrade presents the credential as a
//! `Sec-WebSocket-Protocol` value, the server redeems the ticket, and every
//! later call — the roster, every offer — is resolved through that seat. A
//! credential that holds a ticket and no socket is refused with 403, which is
//! exactly what this client hit the first time it tried to subscribe.
//!
//! So the receive session holds a socket for the life of the meeting. Nothing on
//! the wire is needed to subscribe — the SDP answer carries the SFU's candidates
//! — the socket *is* the membership. [`Seat`] is the smallest thing that can
//! be: it opens the connection, drains frames so the connection stays healthy,
//! and answers one question — is this member still seated?
//!
//! Why a thread rather than a poll on the media loop: the socket has to be read
//! or the server's pings go unanswered and its write buffer fills, but reading
//! must not set the pace of the media loop, which already blocks on UDP for its
//! own tick. So the reader is a plain thread of its own and the session only
//! reads a flag — the same shape the S6 measurement harness proved, which is the
//! only reason to trust the handshake before this crate had one.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error as WsError, Message, WebSocket};

use zoom_client_core::http::encode_segment;
use zoom_client_core::secret::Secret;
use zoom_proto::ws::{SUBPROTOCOL, TOKEN_PROTOCOL_PREFIX};

/// How long the reader blocks on the socket before it re-checks its stop flag.
/// Short enough that a leave joins the thread promptly; long enough that an idle
/// meeting is not a spin.
const IDLE_READ: Duration = Duration::from_millis(250);

/// Why a seat could not be taken. Every variant is a sentence for the user: the
/// meeting screen shows it, and the media thread has nothing else to say.
#[derive(Debug)]
pub enum SeatError {
    /// The deployment's base URL is not one this client opens a socket against.
    Url(String),
    /// The credential cannot be a `Sec-WebSocket-Protocol` value (a token with
    /// a character a header forbids). The server mints hex, so this is a bug,
    /// not a network condition.
    Credential(String),
    /// The server refused the seat: it answered the upgrade with a status and,
    /// usually, its own sentence ("join refused: ...").
    Refused { status: u16, reason: String },
    /// The socket could not be opened or configured.
    Connect(String),
}

impl std::fmt::Display for SeatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Url(e) | Self::Credential(e) | Self::Connect(e) => f.write_str(e),
            Self::Refused { status, reason } if reason.is_empty() => {
                write!(f, "the room refused the seat (HTTP {status})")
            }
            Self::Refused { status, reason } => {
                write!(f, "the room refused the seat (HTTP {status}): {reason}")
            }
        }
    }
}

impl std::error::Error for SeatError {}

/// A held room socket. Dropping it leaves the room and joins the reader.
pub struct Seat {
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    url: String,
}

impl Seat {
    /// Open the meeting socket for `room`, presenting `token` as the credential.
    ///
    /// This is the blocking handshake: it returns once the server has accepted
    /// the upgrade and seated the credential, or with the reason it refused.
    /// After that the socket is read on its own thread and never waited on
    /// again, so the media loop is unaffected.
    pub fn open(base: &str, room: &str, token: &Secret) -> Result<Self, SeatError> {
        let url = ws_url(base, room)?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| SeatError::Url(format!("{url}: {e}")))?;
        // The credential goes in the subprotocol list, as a browser WebSocket
        // must: it can set no other header, and a token in a query string would
        // land in every log. `zr.v1` stays first so the server selects it and
        // never echoes the token back.
        let offered = format!("{SUBPROTOCOL}, {TOKEN_PROTOCOL_PREFIX}{}", token.expose());
        let value = HeaderValue::from_str(&offered).map_err(|_| {
            SeatError::Credential(
                "the participant credential cannot be a subprotocol value".to_string(),
            )
        })?;
        request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, value);

        let (socket, _response) = tungstenite::connect(request).map_err(connect_error)?;
        if let MaybeTlsStream::Plain(tcp) = socket.get_ref()
            && let Err(e) = tcp.set_read_timeout(Some(IDLE_READ))
        {
            return Err(SeatError::Connect(format!(
                "cannot set the room socket's read timeout: {e}"
            )));
        }

        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let reader = std::thread::Builder::new()
            .name("zr-room".into())
            .spawn({
                let stop = Arc::clone(&stop);
                let alive = Arc::clone(&alive);
                move || reader(socket, stop, alive)
            })
            .map_err(|e| {
                SeatError::Connect(format!("cannot start the room socket's reader: {e}"))
            })?;

        Ok(Self {
            stop,
            alive,
            reader: Some(reader),
            url,
        })
    }

    /// Whether the member is still seated. False once the server closed the
    /// socket — the room ended, or a host removed this participant — and also
    /// once [`stop`](Self) has been set.
    ///
    /// Cheap and lock-free: the media loop may call it every tick.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// The URL the socket was opened on, for a log or a bug report. It carries
    /// no credential: the token travels in a header, never in the URL.
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        // Ask the reader to stop and wait for it. The read timeout bounds the
        // wait, and this runs on the media thread, where a leave is already the
        // end of the meeting.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Read the socket until the server closes it or the seat is dropped.
///
/// Nothing the server sends is acted on: the media session learns what it needs
/// from the SFU directly, and a presence event is the UI's business, not the
/// receive path's. The reader exists to keep the connection healthy — every read
/// queues the pong a ping is due, and every read is a frame the server's write
/// buffer no longer holds.
fn reader(
    mut socket: WebSocket<MaybeTlsStream<TcpStream>>,
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        match socket.read() {
            // The server ended this member's session. Answer the close and stop.
            Ok(Message::Close(_)) => break,
            Ok(_) => {
                // `read` queues a pong for a ping; `flush` puts it on the wire.
                let _ = socket.flush();
            }
            Err(WsError::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    alive.store(false, Ordering::Relaxed);
    let _ = socket.close(None);
}

/// The `ws://` URL of a room's socket, from the deployment's `http://` base.
///
/// The path prefix is preserved, exactly as [`TcpTransport`] preserves it for
/// HTTP: a deployment mounted under `/zr` serves `ws://host/zr/api/rooms/...`,
/// and a client that dropped the prefix would open a socket against the wrong
/// route. The room ID is percent-encoded because it may contain `/`, `#` or `?`.
///
/// [`TcpTransport`]: zoom_client_core::http::TcpTransport
fn ws_url(base: &str, room: &str) -> Result<String, SeatError> {
    let (scheme, rest) = base
        .split_once("://")
        .ok_or_else(|| SeatError::Url(format!("{base}: expected http://host:port")))?;
    let ws = match scheme {
        "http" => "ws",
        "https" => "wss",
        other => {
            return Err(SeatError::Url(format!(
                "{base}: `{other}://` is not a scheme this client opens a room socket on"
            )));
        }
    };
    let (authority, prefix) = match rest.find('/') {
        Some(at) => (&rest[..at], rest[at..].trim_end_matches('/')),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(SeatError::Url(format!("{base}: no host")));
    }
    Ok(format!(
        "{ws}://{authority}{prefix}/api/rooms/{}/ws",
        encode_segment(room)
    ))
}

/// The server's answer to the upgrade, as a sentence, or the reason there was
/// none.
fn connect_error(error: WsError) -> SeatError {
    match error {
        WsError::Http(response) => {
            let status = response.status().as_u16();
            let reason = response
                .body()
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).trim().to_string())
                .unwrap_or_default();
            SeatError::Refused { status, reason }
        }
        other => SeatError::Connect(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_url_follows_the_base_including_its_prefix() {
        assert_eq!(
            ws_url("http://127.0.0.1:8080", "hop-1").unwrap(),
            "ws://127.0.0.1:8080/api/rooms/hop-1/ws"
        );
        // A deployment under a path prefix keeps it, like the HTTP client does.
        assert_eq!(
            ws_url("http://example.test/zr/", "hop-1").unwrap(),
            "ws://example.test/zr/api/rooms/hop-1/ws"
        );
        // A room ID that would break the path is encoded, not pasted.
        assert_eq!(
            ws_url("http://127.0.0.1:8080", "a#b?c/d").unwrap(),
            "ws://127.0.0.1:8080/api/rooms/a%23b%3Fc%2Fd/ws"
        );
        // https maps to wss; without a TLS stack the connect then fails, which
        // is the honest outcome and not a silent downgrade.
        assert_eq!(
            ws_url("https://meet.example", "hop-1").unwrap(),
            "wss://meet.example/api/rooms/hop-1/ws"
        );
    }

    #[test]
    fn a_base_that_is_not_a_url_is_named_as_one() {
        assert!(matches!(
            ws_url("meet.example:8080", "hop-1"),
            Err(SeatError::Url(_))
        ));
        assert!(matches!(
            ws_url("ftp://meet.example", "hop-1"),
            Err(SeatError::Url(_))
        ));
        assert!(matches!(ws_url("http://", "hop-1"), Err(SeatError::Url(_))));
    }

    #[test]
    fn a_refusal_keeps_the_servers_words_and_its_status() {
        let refused = SeatError::Refused {
            status: 403,
            reason: "join refused: not a member of this room".to_string(),
        };
        let shown = refused.to_string();
        assert!(shown.contains("403"), "{shown}");
        assert!(shown.contains("not a member of this room"), "{shown}");
        // With no body, the status is still named rather than a blank sentence.
        let bare = SeatError::Refused {
            status: 404,
            reason: String::new(),
        };
        assert!(bare.to_string().contains("404"), "{bare}");
    }

    #[test]
    fn the_credential_never_appears_in_the_url() {
        // The token rides in a header. A URL that carried it would be a token
        // in every log and every `Referer`.
        let url = ws_url("http://127.0.0.1:8080", "hop-1").unwrap();
        assert!(!url.contains("zr.auth"), "{url}");
    }
}
