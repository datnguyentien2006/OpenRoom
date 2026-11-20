//! The HTTP half of the wire, blocking, over an injected transport.
//!
//! The client has no async runtime by decision (ADR-0023): sockets are opened,
//! written and read on a thread the app owns, and the UI never waits on one.
//! That leaves two pieces to keep apart — the *calls* (typed, testable, here)
//! and the *socket* ([`TcpTransport`], thirty lines of `std::net`) — so every
//! refusal the server can produce is exercised in tests without a server.
//!
//! ## What M1 does not have
//!
//! **No TLS.** [`TcpTransport`] speaks plain HTTP and refuses an `https://` base
//! with a reason instead of silently downgrading. The M1 end-to-end flow runs
//! against `zoomd` on localhost; a TLS client is M2 work, because the client
//! needs a different stack from the server's (`axum-server`'s rustls is a
//! server-side API, and the certificate the dev CA issues is not the one a
//! shipping client would trust).
//!
//! ## Why the bodies are `zoom-proto` types
//!
//! They are the same structs the server parses. A field renamed on either side
//! is a compile error, not a silently-empty form.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use zoom_proto::api::{CreateRoom, Issued, JoinRoom, Mode};

use crate::join::JoinFailure;

/// One request, as the transport sees it. `path` includes the query string, if
/// any, and is already percent-encoded by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: &'static str,
    pub path: String,
    pub body: Option<Vec<u8>>,
}

/// One response, before interpretation. The body is kept as bytes: an error
/// body is the server's sentence, and it is shown as sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Why a request produced no response at all. Distinct from a response that
/// says "no": that is [`ApiError::Refused`], and the server's words survive it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// The base URL is not something this transport speaks, e.g. `https://` in
    /// M1.
    Unsupported(String),
    /// The address could not be resolved or connected to.
    Connect(String),
    /// Connected, but the exchange did not finish.
    Io(String),
    /// A response that is not HTTP/1.x as this parser understands it.
    Malformed(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(s) | Self::Connect(s) | Self::Io(s) | Self::Malformed(s) => {
                f.write_str(s)
            }
        }
    }
}

/// Something that can carry a request. Tests inject a table of canned answers;
/// the binary injects [`TcpTransport`].
pub trait Transport: Send + Sync + 'static {
    fn request(&self, request: &Request) -> Result<Response, TransportError>;
}

/// The real socket: HTTP/1.1 over `std::net::TcpStream`, one connection per
/// request (`Connection: close`).
///
/// One connection per call is deliberate. A keep-alive pool would be faster and
/// would also be the first thing in this crate that can get into a state a test
/// cannot reproduce; the client makes a handful of calls per meeting.
#[derive(Clone, Debug)]
pub struct TcpTransport {
    host: String,
    port: u16,
    /// Everything before the first `/api` in the base URL, so a deployment
    /// mounted under a path prefix keeps working.
    prefix: String,
    timeout: Duration,
}

impl TcpTransport {
    /// Parse `http://host:port[/prefix]`.
    pub fn parse(base: &str) -> Result<Self, TransportError> {
        let rest = if let Some(rest) = base.strip_prefix("http://") {
            rest
        } else if base.starts_with("https://") {
            return Err(TransportError::Unsupported(format!(
                "{base}: the M1 client has no TLS stack; point it at zoomd over http on localhost"
            )));
        } else {
            return Err(TransportError::Unsupported(format!(
                "{base}: expected http://host:port"
            )));
        };

        let (authority, prefix) = match rest.find('/') {
            Some(at) => (&rest[..at], rest[at..].trim_end_matches('/')),
            None => (rest, ""),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (
                host.to_string(),
                port.parse::<u16>().map_err(|_| {
                    TransportError::Unsupported(format!("{base}: bad port `{port}`"))
                })?,
            ),
            None => (authority.to_string(), 80),
        };
        if host.is_empty() {
            return Err(TransportError::Unsupported(format!("{base}: no host")));
        }

        Ok(Self {
            host,
            port,
            prefix: prefix.to_string(),
            timeout: Duration::from_secs(10),
        })
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl Transport for TcpTransport {
    fn request(&self, request: &Request) -> Result<Response, TransportError> {
        let addr = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| TransportError::Connect(format!("{}:{}: {e}", self.host, self.port)))?
            .next()
            .ok_or_else(|| {
                TransportError::Connect(format!("{}:{}: no address", self.host, self.port))
            })?;

        let mut stream = TcpStream::connect_timeout(&addr, self.timeout)
            .map_err(|e| TransportError::Connect(format!("{addr}: {e}")))?;
        stream
            .set_read_timeout(Some(self.timeout))
            .and_then(|()| stream.set_write_timeout(Some(self.timeout)))
            .map_err(|e| TransportError::Io(e.to_string()))?;

        let body = request.body.as_deref().unwrap_or(b"");
        let mut head = format!(
            "{} {}{} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: {}\r\nConnection: close\r\n",
            request.method,
            self.prefix,
            request.path,
            self.host,
            self.port,
            crate::USER_AGENT,
        );
        if request.body.is_some() {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));

        stream
            .write_all(head.as_bytes())
            .and_then(|()| stream.write_all(body))
            .and_then(|()| stream.flush())
            .map_err(|e| TransportError::Io(e.to_string()))?;

        let mut raw = Vec::new();
        stream
            .take(1 << 20)
            .read_to_end(&mut raw)
            .map_err(|e| TransportError::Io(e.to_string()))?;
        parse_response(&raw)
    }
}

/// Split an HTTP/1.x response into status and body.
///
/// `Connection: close` means the body is everything after the head, except that
/// a `Transfer-Encoding: chunked` response frames it — and a server is allowed
/// to answer that way even when asked to close, so both are handled.
fn parse_response(raw: &[u8]) -> Result<Response, TransportError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| TransportError::Malformed("no header terminator".into()))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let body = &raw[split + 4..];

    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| TransportError::Malformed(format!("bad status line: {head:?}")))?;

    let chunked = head.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });

    let body = if chunked {
        decode_chunked(body)?
    } else {
        body.to_vec()
    };

    Ok(Response { status, body })
}

fn decode_chunked(mut raw: &[u8]) -> Result<Vec<u8>, TransportError> {
    let mut out = Vec::new();
    loop {
        let line_end = raw
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| TransportError::Malformed("chunk size without CRLF".into()))?;
        let size_text = String::from_utf8_lossy(&raw[..line_end]);
        let size = usize::from_str_radix(size_text.trim(), 16)
            .map_err(|_| TransportError::Malformed(format!("bad chunk size: {size_text:?}")))?;
        raw = &raw[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if raw.len() < size + 2 {
            return Err(TransportError::Malformed(
                "chunk shorter than its size".into(),
            ));
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size + 2..];
    }
}

/// Percent-encode one path segment. Room IDs may contain `#`, `?` and `/` —
/// they are printable, and the domain allows them — so they cannot be pasted
/// into a path.
pub fn encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A call that got an answer, or the reason it did not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiError {
    /// No response. Retryable in the sense that nothing was decided.
    Transport(TransportError),
    /// The server said no, with a classification the join screen can show.
    Refused(JoinFailure),
    /// The server said yes with a body this client cannot read. That is a
    /// contract violation, and it is reported as one rather than guessed at.
    Decode(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(e) => write!(f, "{e}"),
            Self::Refused(failure) => write!(f, "{}", failure.code()),
            Self::Decode(e) => write!(f, "unreadable answer: {e}"),
        }
    }
}

impl From<TransportError> for ApiError {
    fn from(value: TransportError) -> Self {
        Self::Transport(value)
    }
}

/// The typed calls. `T` is the transport; the binary uses [`TcpTransport`].
pub struct Api<T: Transport> {
    transport: T,
}

impl<T: Transport> Api<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// `GET /api/mode` — the deployment's auth mode and room-ID rules.
    pub fn mode(&self) -> Result<Mode, ApiError> {
        self.get_json("/api/mode")
    }

    /// `POST /api/rooms` — create a meeting; the caller is seated as host.
    pub fn create(&self, request: &CreateRoom) -> Result<Issued, ApiError> {
        self.post_json("/api/rooms", request)
    }

    /// `POST /api/rooms/{id}/join` — redeem a seat as a guest.
    pub fn join(&self, room_id: &str, request: &JoinRoom) -> Result<Issued, ApiError> {
        self.post_json(
            &format!("/api/rooms/{}/join", encode_segment(room_id)),
            request,
        )
    }

    fn get_json<R: DeserializeOwned>(&self, path: &str) -> Result<R, ApiError> {
        self.exchange(Request {
            method: "GET",
            path: path.to_string(),
            body: None,
        })
    }

    fn post_json<B: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<R, ApiError> {
        let encoded = serde_json::to_vec(body)
            .map_err(|e| ApiError::Decode(format!("cannot encode request: {e}")))?;
        self.exchange(Request {
            method: "POST",
            path: path.to_string(),
            body: Some(encoded),
        })
    }

    fn exchange<R: DeserializeOwned>(&self, request: Request) -> Result<R, ApiError> {
        let response = self.transport.request(&request)?;
        if (200..300).contains(&response.status) {
            serde_json::from_slice(&response.body)
                .map_err(|e| ApiError::Decode(format!("{}: {e}", request.path)))
        } else {
            Err(ApiError::Refused(JoinFailure::from_refusal(
                response.status,
                &response.text(),
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A transport that answers from a table and records what it was asked.
    struct Fake {
        answer: Response,
        seen: Mutex<Vec<Request>>,
    }

    impl Fake {
        fn new(status: u16, body: &str) -> Self {
            Self {
                answer: Response {
                    status,
                    body: body.as_bytes().to_vec(),
                },
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl Transport for Fake {
        fn request(&self, request: &Request) -> Result<Response, TransportError> {
            self.seen.lock().unwrap().push(request.clone());
            Ok(self.answer.clone())
        }
    }

    fn issued_body() -> String {
        serde_json::json!({
            "room_id": "hop-1",
            "participant_id": "p-1",
            "token": "tok_secret",
            "has_passcode": false
        })
        .to_string()
    }

    #[test]
    fn creating_a_room_sends_the_wire_body_and_reads_the_seat() {
        let api = Api::new(Fake::new(201, &issued_body()));
        let issued = api
            .create(&CreateRoom {
                room_id: "hop-1".into(),
                display_name: "An".into(),
                passcode: String::new(),
                mute_mode: None,
            })
            .unwrap();
        assert_eq!(issued.room_id, "hop-1");

        let seen = api.transport().seen.lock().unwrap();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/api/rooms");
        let sent: serde_json::Value =
            serde_json::from_slice(seen[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(sent["room_id"], "hop-1");
        assert_eq!(sent["display_name"], "An");
    }

    #[test]
    fn a_room_id_that_needs_encoding_survives_the_path() {
        let api = Api::new(Fake::new(200, &issued_body()));
        api.join(
            "a#b?c/d",
            &JoinRoom {
                display_name: "An".into(),
                passcode: String::new(),
                token: None,
            },
        )
        .unwrap();
        let seen = api.transport().seen.lock().unwrap();
        assert_eq!(seen[0].path, "/api/rooms/a%23b%3Fc%2Fd/join");
    }

    #[test]
    fn a_refusal_keeps_the_servers_sentence_and_its_class() {
        let api = Api::new(Fake::new(403, r#"{"error":"the room is locked"}"#));
        let error = api
            .join(
                "hop-1",
                &JoinRoom {
                    display_name: "An".into(),
                    passcode: String::new(),
                    token: None,
                },
            )
            .unwrap_err();
        assert!(matches!(
            error,
            ApiError::Refused(JoinFailure::Locked { .. })
        ));
    }

    #[test]
    fn an_unreadable_success_is_a_contract_violation_not_a_guess() {
        let api = Api::new(Fake::new(200, "{}"));
        let error = api.mode().unwrap_err();
        assert!(matches!(error, ApiError::Decode(_)), "{error:?}");
    }

    #[test]
    fn https_is_refused_with_a_reason_rather_than_downgraded() {
        let error = TcpTransport::parse("https://meet.example").unwrap_err();
        assert!(matches!(error, TransportError::Unsupported(_)));
        assert!(error.to_string().contains("TLS"), "{error}");
    }

    #[test]
    fn the_base_url_splits_into_authority_and_prefix() {
        let t = TcpTransport::parse("http://127.0.0.1:8080").unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.prefix.as_str()),
            ("127.0.0.1", 8080, "")
        );
        let t = TcpTransport::parse("http://example.test/zr/").unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.prefix.as_str()),
            ("example.test", 80, "/zr")
        );
    }

    #[test]
    fn a_chunked_body_is_decoded() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        let response = parse_response(raw).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.text(), "hello");
    }

    #[test]
    fn a_garbage_response_is_named_as_malformed() {
        assert!(matches!(
            parse_response(b"not http at all"),
            Err(TransportError::Malformed(_))
        ));
    }
}
