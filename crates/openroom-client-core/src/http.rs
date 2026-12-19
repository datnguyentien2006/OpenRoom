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
//! against `openroomd` on localhost; a TLS client is M2 work, because the client
//! needs a different stack from the server's (`axum-server`'s rustls is a
//! server-side API, and the certificate the dev CA issues is not the one a
//! shipping client would trust).
//!
//! ## Why the bodies are `openroom-proto` types
//!
//! They are the same structs the server parses. A field renamed on either side
//! is a compile error, not a silently-empty form.

use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use openroom_proto::api::{
    CoHostBody, CreateRoom, Issued, JoinRoom, LockBody, Mode, Roster, SharePolicy, SharePolicyBody,
    StopShareBody, TargetBody, VideoKind,
};
use openroom_proto::breakout::{
    BreakoutAnnounceRequest, BreakoutCloseRequest, BreakoutExtendRequest, BreakoutJoinRequest,
    BreakoutMoveRequest, BreakoutOpenRequest, BreakoutSnapshot, BreakoutTreeState,
};
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::join::JoinFailure;
use crate::secret::Secret;

/// One request, as the transport sees it. `path` includes the query string, if
/// any, and is already percent-encoded by the caller.
///
/// `bearer` is the participant credential, and it is a `String` rather than a
/// [`Secret`] for two reasons: a request has to be `Clone` for a transport to
/// retry it, and `Secret` is deliberately not; and the bytes have to exist as
/// bytes to be written to a socket. What `Secret` buys is kept anyway — this
/// type has no `Serialize` impl, and its `Debug` prints the credential as
/// `<redacted>` — so the two leaks `Secret` exists to stop are both closed by
/// construction. Reading the value out of a `Secret` still happens at exactly
/// one place: [`Api::offer`].
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: &'static str,
    pub path: String,
    pub body: Option<Vec<u8>>,
    /// Presented as `Authorization: Bearer <value>`; never printed.
    pub bearer: Option<String>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("body", &self.body)
            .field("bearer", &self.bearer.as_ref().map(|_| "<redacted>"))
            .finish()
    }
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
                "{base}: the M1 client has no TLS stack; point it at openroomd over http on localhost"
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
        // Built before the socket is opened, so a credential the transport
        // refuses fails as a request and not as a connection.
        let authorization = match &request.bearer {
            Some(token) => {
                // A token comes from the server, so a line break in it would be
                // a server bug — but a header is built by concatenation, and a
                // value that can split it is a request-splitting hole either
                // way, so it is refused rather than escaped.
                if token.bytes().any(|b| b == b'\r' || b == b'\n') {
                    return Err(TransportError::Unsupported(
                        "the participant token contains a line break; refusing to build a header from it"
                            .into(),
                    ));
                }
                Some(format!("Authorization: Bearer {token}\r\n"))
            }
            None => None,
        };

        // Every address the name resolves to, in the resolver's order, not just
        // the first. On Windows `localhost` resolves to IPv6 `[::1]` ahead of
        // IPv4 `127.0.0.1`, and `openroomd` listens on the IPv4 loopback only, so
        // taking the first address made `http://localhost:8080` fail with
        // `[::1]:8080 os error 10061` while `http://127.0.0.1:8080` worked. A
        // happy-eyeballs-style fallback across all addresses is what a client
        // that says `localhost` owes the user.
        let addrs: Vec<SocketAddr> = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| TransportError::Connect(format!("{}:{}: {e}", self.host, self.port)))?
            .collect();
        if addrs.is_empty() {
            return Err(TransportError::Connect(format!(
                "{}:{}: no address",
                self.host, self.port
            )));
        }

        let mut stream = connect_any(&addrs, self.timeout)?;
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
        if let Some(line) = authorization {
            head.push_str(&line);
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

/// Open the first of `addrs` that accepts a connection, in order.
///
/// A host name resolves to a list — `localhost` is both `[::1]` and
/// `127.0.0.1` on Windows — and a server may listen on only one of them. Trying
/// each in turn (rather than the first alone) is what makes `localhost` work
/// whichever family the server bound. The error names every address it tried so
/// a real refusal is not mistaken for a resolver failure.
fn connect_any(addrs: &[SocketAddr], timeout: Duration) -> Result<TcpStream, TransportError> {
    let mut tried = Vec::with_capacity(addrs.len());
    for addr in addrs {
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(e) => tried.push(format!("{addr}: {e}")),
        }
    }
    Err(TransportError::Connect(tried.join("; ")))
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

/// Which of the two media sessions an offer opens.
///
/// The SFU holds one of each per participant (ADR-0023: the two-session layout
/// the browser gate validated), so a participant with a camera and a speaker
/// has a publisher session and a subscriber session, not one of each direction
/// per track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferKind {
    /// This participant's camera and microphone, sent.
    Pub,
    /// Everyone else's streams, received.
    Sub,
}

impl OfferKind {
    /// The wire's word for it (`OfferBody::kind`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pub => "pub",
            Self::Sub => "sub",
        }
    }
}

/// Who the server says holds the presenter slot, the answer to a floor claim.
///
/// `POST /api/rooms/{id}/share` answers `{"presenter_id": "..."}`: the id of
/// the participant now presenting, which on a self-claim is the caller's own
/// id. The field is `#[serde(default)]` because it is the one field that can be
/// absent — a server that answers a claim without naming the holder, or an
/// older build, still parses to the empty id rather than failing the call. An
/// empty `presenter_id` therefore means "the server confirmed the claim but
/// named no one", and the caller must not read it as a stranger's id.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ShareClaim {
    #[serde(default)]
    pub presenter_id: String,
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

    /// `GET /api/rooms/{id}/roster` — the seated members, for the subscriber's
    /// offer list and for a client that reconnected.
    ///
    /// Authenticated: only a seated member may read the roster, so this is one
    /// of the calls that presents the participant credential.
    pub fn roster(&self, room_id: &str, token: &Secret) -> Result<Roster, ApiError> {
        self.exchange(Request {
            method: "GET",
            path: format!("/api/rooms/{}/roster", encode_segment(room_id)),
            body: None,
            bearer: Some(token.expose().to_string()),
        })
    }

    /// `POST /api/rooms/{id}/offer` — one media session's SDP exchange.
    ///
    /// `kind` picks the session shape: the SFU holds one publisher and one
    /// subscriber session per participant. The SDP is str0m's own JSON in both
    /// directions — `str0m` lives in `openroom-client-media` and this crate must not
    /// depend on it (ADR-0023), so the offer crosses as a `serde_json::Value`
    /// and the answer comes back the same way, unparsed.
    ///
    /// `wanted` is the subscriber's list of participants, in the order it added
    /// its m-lines; the SFU answers in that order, which is how a mid becomes a
    /// person. A publisher passes `None`. The server refuses a list it cannot
    /// serve exactly, so a stale roster fails loudly instead of crossing streams.
    ///
    /// `video_kinds` is one tag per `m=video` section of `sdp`, in the offer's
    /// own order: a `camera` per participant, or a `[Camera, Screen]` pair each
    /// when the subscriber asks for screen shares. The SFU binds its routes from
    /// this list, so a tag in the wrong position would bind a screen to a camera
    /// tile. An empty slice is written as an absent field, the shape that
    /// predates screen share (camera-only).
    pub fn offer(
        &self,
        room_id: &str,
        kind: OfferKind,
        sdp: &serde_json::Value,
        wanted: Option<&[String]>,
        video_kinds: &[VideoKind],
        token: &Secret,
    ) -> Result<serde_json::Value, ApiError> {
        // The one place a `Secret` is read out for the wire. Everything this
        // crate sends without a credential says so by passing `None`, not by
        // forgetting to pass one.
        let body = serde_json::to_vec(&openroom_proto::api::OfferBody {
            kind: kind.as_str().to_string(),
            sdp: sdp.clone(),
            wanted: wanted.map(<[String]>::to_vec),
            video_kinds: video_kinds.to_vec(),
        })
        .map_err(|e| ApiError::Decode(format!("cannot encode the offer: {e}")))?;

        self.exchange(Request {
            method: "POST",
            path: format!("/api/rooms/{}/offer", encode_segment(room_id)),
            body: Some(body),
            bearer: Some(token.expose().to_string()),
        })
    }

    /// `POST /api/rooms/{id}/share` - claim the single presenter slot. The server
    /// is the authority: 409 means someone else is presenting and is NOT preempted;
    /// 403 means the room policy forbids this participant.
    ///
    /// The call carries no body: the claim names the caller through the
    /// credential it presents, so there is nothing to send but the token. The
    /// claim binds no capture of its own, so both orders are safe. A caller
    /// that opens its source first (the web client) never claims when the open
    /// fails, and drops the capture if the claim is refused; one that claims
    /// first (the desktop does) releases the slot when the source it then opens
    /// does not come up. Either way a failed start cannot leave the slot held
    /// with nothing behind it.
    pub fn start_share(&self, room_id: &str, token: &Secret) -> Result<ShareClaim, ApiError> {
        self.exchange(Request {
            method: "POST",
            path: format!("/api/rooms/{}/share", encode_segment(room_id)),
            body: None,
            bearer: Some(token.expose().to_string()),
        })
    }

    /// `POST /api/rooms/{id}/stop-share` - end a share (self, or a moderated stop
    /// naming another participant).
    ///
    /// The target is always named: a presenter stops itself, a moderator stops
    /// someone else, and the domain decides which of the two this credential
    /// may do. The server's answer carries a summary the caller does not read,
    /// so a 2xx is accepted with its body ignored.
    pub fn stop_share(
        &self,
        room_id: &str,
        token: &Secret,
        participant_id: &str,
    ) -> Result<(), ApiError> {
        let body = serde_json::to_vec(&StopShareBody {
            participant_id: participant_id.to_string(),
        })
        .map_err(|e| ApiError::Decode(format!("cannot encode the stop-share: {e}")))?;
        self.exchange_no_body(Request {
            method: "POST",
            path: format!("/api/rooms/{}/stop-share", encode_segment(room_id)),
            body: Some(body),
            bearer: Some(token.expose().to_string()),
        })
    }

    /// `POST /api/rooms/{id}/lock` - a host or co-host locks or unlocks the
    /// room. Locking refuses new arrivals; already-seated members are unaffected.
    pub fn set_locked(&self, room_id: &str, token: &Secret, locked: bool) -> Result<(), ApiError> {
        let body = serde_json::to_vec(&LockBody { locked })
            .map_err(|e| ApiError::Decode(format!("cannot encode the lock: {e}")))?;
        self.moderate(room_id, "lock", body, token)
    }

    /// `POST /api/rooms/{id}/mute` - a host (any participant) or co-host (a guest
    /// only) forces a participant's microphone down. In a strict room the
    /// participant's own media-state updates cannot clear it while the mute
    /// stands; in the default allow mode their own unmute is accepted and clears
    /// the flag (ADR-0018).
    pub fn mute(
        &self,
        room_id: &str,
        token: &Secret,
        participant_id: &str,
    ) -> Result<(), ApiError> {
        self.target_post(room_id, "mute", participant_id, token)
    }

    /// `POST /api/rooms/{id}/release` - lift a host mute so the participant may
    /// unmute themselves again (ADR-0018).
    pub fn release(
        &self,
        room_id: &str,
        token: &Secret,
        participant_id: &str,
    ) -> Result<(), ApiError> {
        self.target_post(room_id, "release", participant_id, token)
    }

    /// `POST /api/rooms/{id}/remove` - a host or co-host removes a participant.
    /// The seat is gone and re-entry is refused until an allow-back (ADR-0017).
    pub fn remove(
        &self,
        room_id: &str,
        token: &Secret,
        participant_id: &str,
    ) -> Result<(), ApiError> {
        self.target_post(room_id, "remove", participant_id, token)
    }

    /// `POST /api/rooms/{id}/host` - transfer the host role to another seated
    /// participant. Only the current host may do this.
    pub fn set_host(
        &self,
        room_id: &str,
        token: &Secret,
        participant_id: &str,
    ) -> Result<(), ApiError> {
        self.target_post(room_id, "host", participant_id, token)
    }

    /// `POST /api/rooms/{id}/co-host` - a host appoints a co-host or revokes one.
    pub fn set_co_host(
        &self,
        room_id: &str,
        token: &Secret,
        participant_id: &str,
        co_host: bool,
    ) -> Result<(), ApiError> {
        let body = serde_json::to_vec(&CoHostBody {
            participant_id: participant_id.to_string(),
            co_host,
        })
        .map_err(|e| ApiError::Decode(format!("cannot encode the co-host: {e}")))?;
        self.moderate(room_id, "co-host", body, token)
    }

    /// `POST /api/rooms/{id}/share-policy` - a host or co-host narrows screen
    /// sharing to the host, or reopens it to everyone.
    pub fn set_share_policy(
        &self,
        room_id: &str,
        token: &Secret,
        policy: SharePolicy,
    ) -> Result<(), ApiError> {
        let body = serde_json::to_vec(&SharePolicyBody { policy })
            .map_err(|e| ApiError::Decode(format!("cannot encode the share policy: {e}")))?;
        self.moderate(room_id, "share-policy", body, token)
    }

    // -- breakout rooms -------------------------------------------------------

    /// `GET /api/rooms/{id}/breakout` - the caller's authoritative breakout
    /// snapshot for the room (or its meeting tree) they are seated in.
    pub fn breakout_status(
        &self,
        room_id: &str,
        token: &Secret,
    ) -> Result<BreakoutSnapshot, ApiError> {
        self.authed_json(
            "GET",
            &format!("/api/rooms/{}/breakout", encode_segment(room_id)),
            None::<&()>,
            token,
        )
    }

    /// `POST /api/rooms/{id}/breakout/open` (host only) - open the breakout
    /// session and answer with the caller's snapshot.
    pub fn breakout_open(
        &self,
        room_id: &str,
        token: &Secret,
        request: &BreakoutOpenRequest,
    ) -> Result<BreakoutSnapshot, ApiError> {
        self.authed_json(
            "POST",
            &format!("/api/rooms/{}/breakout/open", encode_segment(room_id)),
            Some(request),
            token,
        )
    }

    /// `POST /api/rooms/{id}/breakout/move` (host only) - move one participant
    /// between Main and a breakout room.
    pub fn breakout_move(
        &self,
        room_id: &str,
        token: &Secret,
        request: &BreakoutMoveRequest,
    ) -> Result<Option<BreakoutTreeState>, ApiError> {
        self.authed_json(
            "POST",
            &format!("/api/rooms/{}/breakout/move", encode_segment(room_id)),
            Some(request),
            token,
        )
    }

    /// `POST /api/rooms/{id}/breakout/join` - self-select into a room, return
    /// to Main, or the host hopping.
    pub fn breakout_join(
        &self,
        room_id: &str,
        token: &Secret,
        request: &BreakoutJoinRequest,
    ) -> Result<Option<BreakoutTreeState>, ApiError> {
        self.authed_json(
            "POST",
            &format!("/api/rooms/{}/breakout/join", encode_segment(room_id)),
            Some(request),
            token,
        )
    }

    /// `POST /api/rooms/{id}/breakout/announce` (host only).
    pub fn breakout_announce(
        &self,
        room_id: &str,
        token: &Secret,
        text: &str,
    ) -> Result<(), ApiError> {
        let request = BreakoutAnnounceRequest {
            text: text.to_string(),
        };
        self.authed_no_body(
            &format!("/api/rooms/{}/breakout/announce", encode_segment(room_id)),
            &request,
            token,
        )
    }

    /// `POST /api/rooms/{id}/breakout/help` - a member inside a breakout asks
    /// the host for help (the server enforces the per-room cooldown).
    pub fn breakout_help(&self, room_id: &str, token: &Secret) -> Result<(), ApiError> {
        self.exchange_no_body(Request {
            method: "POST",
            path: format!("/api/rooms/{}/breakout/help", encode_segment(room_id)),
            body: None,
            bearer: Some(token.expose().to_string()),
        })
    }

    /// `POST /api/rooms/{id}/breakout/extend` (host only).
    pub fn breakout_extend(
        &self,
        room_id: &str,
        token: &Secret,
        added_secs: u32,
    ) -> Result<Option<BreakoutTreeState>, ApiError> {
        self.authed_json(
            "POST",
            &format!("/api/rooms/{}/breakout/extend", encode_segment(room_id)),
            Some(&BreakoutExtendRequest { added_secs }),
            token,
        )
    }

    /// `POST /api/rooms/{id}/breakout/close` (host only) - start the closing
    /// countdown (or close at once with a zero countdown).
    pub fn breakout_close(
        &self,
        room_id: &str,
        token: &Secret,
        countdown_secs: u16,
    ) -> Result<Option<BreakoutTreeState>, ApiError> {
        self.authed_json(
            "POST",
            &format!("/api/rooms/{}/breakout/close", encode_segment(room_id)),
            Some(&BreakoutCloseRequest { countdown_secs }),
            token,
        )
    }

    /// One authenticated JSON call: optional body in, JSON answer out.
    fn authed_json<B: Serialize, R: DeserializeOwned>(
        &self,
        method: &'static str,
        path: &str,
        body: Option<&B>,
        token: &Secret,
    ) -> Result<R, ApiError> {
        let encoded = match body {
            Some(body) => Some(
                serde_json::to_vec(body)
                    .map_err(|e| ApiError::Decode(format!("cannot encode {path}: {e}")))?,
            ),
            None => None,
        };
        self.exchange(Request {
            method,
            path: path.to_string(),
            body: encoded,
            bearer: Some(token.expose().to_string()),
        })
    }

    /// An authenticated POST whose success body the caller does not need.
    fn authed_no_body<B: Serialize>(
        &self,
        path: &str,
        body: &B,
        token: &Secret,
    ) -> Result<(), ApiError> {
        let encoded = serde_json::to_vec(body)
            .map_err(|e| ApiError::Decode(format!("cannot encode {path}: {e}")))?;
        self.exchange_no_body(Request {
            method: "POST",
            path: path.to_string(),
            body: Some(encoded),
            bearer: Some(token.expose().to_string()),
        })
    }

    /// A moderation call that names one participant ([`TargetBody`]): mute,
    /// release, remove and host-transfer all share this shape.
    fn target_post(
        &self,
        room_id: &str,
        action: &str,
        participant_id: &str,
        token: &Secret,
    ) -> Result<(), ApiError> {
        let body = serde_json::to_vec(&TargetBody {
            participant_id: participant_id.to_string(),
        })
        .map_err(|e| ApiError::Decode(format!("cannot encode the {action}: {e}")))?;
        self.moderate(room_id, action, body, token)
    }

    /// POST one moderation body to `/api/rooms/{id}/{action}` and accept a 2xx
    /// whose success body the caller does not read.
    fn moderate(
        &self,
        room_id: &str,
        action: &str,
        body: Vec<u8>,
        token: &Secret,
    ) -> Result<(), ApiError> {
        self.exchange_no_body(Request {
            method: "POST",
            path: format!("/api/rooms/{}/{}", encode_segment(room_id), action),
            body: Some(body),
            bearer: Some(token.expose().to_string()),
        })
    }

    fn get_json<R: DeserializeOwned>(&self, path: &str) -> Result<R, ApiError> {
        self.exchange(Request {
            method: "GET",
            path: path.to_string(),
            body: None,
            bearer: None,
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
            bearer: None,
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

    /// The same exchange as [`exchange`](Self::exchange), for a call whose
    /// success body the caller does not need. A 2xx is success whatever it says
    /// — including an empty body, which is not valid JSON and would otherwise be
    /// reported as a contract violation — while a non-2xx keeps the server's
    /// sentence and its class exactly as `exchange` does.
    fn exchange_no_body(&self, request: Request) -> Result<(), ApiError> {
        let response = self.transport.request(&request)?;
        if (200..300).contains(&response.status) {
            Ok(())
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
                transition_token: None,
            },
        )
        .unwrap();
        let seen = api.transport().seen.lock().unwrap();
        assert_eq!(seen[0].path, "/api/rooms/a%23b%3Fc%2Fd/join");
    }

    #[test]
    fn an_offer_goes_to_the_room_as_a_subscription_with_the_credential() {
        let answer = serde_json::json!({ "type": "answer", "sdp": "v=0\r\n" });
        let api = Api::new(Fake::new(200, &answer.to_string()));
        let sdp = serde_json::json!({
            "type": "offer",
            "sdp": "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n",
        });
        let wanted = vec!["p-one".to_string(), "p-two".to_string()];
        let kinds = [
            VideoKind::Camera,
            VideoKind::Screen,
            VideoKind::Camera,
            VideoKind::Screen,
        ];

        let returned = api
            .offer(
                "hop#1",
                OfferKind::Sub,
                &sdp,
                Some(&wanted),
                &kinds,
                &Secret::new("tok_live_9f3a"),
            )
            .unwrap();

        assert_eq!(returned, answer);
        let seen = api.transport().seen.lock().unwrap();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/api/rooms/hop%231/offer");
        assert_eq!(seen[0].bearer.as_deref(), Some("tok_live_9f3a"));
        let sent: serde_json::Value =
            serde_json::from_slice(seen[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(sent["kind"], "sub");
        assert_eq!(sent["sdp"], sdp);
        // Positional, not a set: the order is what maps an answer's m-lines
        // back onto people.
        assert_eq!(sent["wanted"], serde_json::json!(["p-one", "p-two"]));
        // The camera/screen tag rides the same order as the m-lines, so the SFU
        // can bind a route without counting mids.
        assert_eq!(
            sent["video_kinds"],
            serde_json::json!(["camera", "screen", "camera", "screen"])
        );
    }

    #[test]
    fn a_publishers_offer_carries_no_subscriber_list_at_all() {
        let api = Api::new(Fake::new(200, "{}"));
        let sdp = serde_json::json!({ "type": "offer", "sdp": "v=0\r\n" });

        api.offer(
            "hop-1",
            OfferKind::Pub,
            &sdp,
            None,
            &[VideoKind::Camera],
            &Secret::new("tok_live_9f3a"),
        )
        .unwrap();

        let seen = api.transport().seen.lock().unwrap();
        let sent: serde_json::Value =
            serde_json::from_slice(seen[0].body.as_ref().unwrap()).unwrap();
        // Omitted rather than null: an absent field is what older servers and
        // the browser client already send.
        assert!(sent.get("wanted").is_none(), "{sent}");
        assert_eq!(sent["video_kinds"], serde_json::json!(["camera"]));
    }

    #[test]
    fn starting_a_share_claims_the_slot_at_the_share_route_with_the_credential() {
        let api = Api::new(Fake::new(200, r#"{"presenter_id":"p-share"}"#));
        let claim = api
            .start_share("hop#1", &Secret::new("tok_live_9f3a"))
            .unwrap();
        assert_eq!(
            claim,
            ShareClaim {
                presenter_id: "p-share".into()
            }
        );

        let seen = api.transport().seen.lock().unwrap();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/api/rooms/hop%231/share");
        assert_eq!(seen[0].bearer.as_deref(), Some("tok_live_9f3a"));
        // The floor claim is its own route. It must never be sent to the media
        // `offer` path, where a bodyless POST would be read as a malformed SDP
        // offer instead of a claim to the stage.
        assert_ne!(seen[0].path, "/api/rooms/hop%231/offer");
        assert!(
            seen[0].body.is_none(),
            "the claim names the caller by its credential"
        );
    }

    #[test]
    fn a_share_answer_that_omits_the_presenter_id_reads_as_no_one_named() {
        // The field is optional on the wire; a body without it must decode to
        // the empty id, not fail the call or panic.
        let api = Api::new(Fake::new(200, "{}"));
        let claim = api
            .start_share("hop-1", &Secret::new("tok_live_9f3a"))
            .unwrap();
        assert_eq!(claim.presenter_id, "");
    }

    #[test]
    fn stopping_a_share_names_the_target_in_the_wire_body() {
        let api = Api::new(Fake::new(200, r#"{"stopped":"p-2"}"#));
        api.stop_share("hop#1", &Secret::new("tok_live_9f3a"), "p-2")
            .unwrap();

        let seen = api.transport().seen.lock().unwrap();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/api/rooms/hop%231/stop-share");
        assert_eq!(seen[0].bearer.as_deref(), Some("tok_live_9f3a"));
        let sent: serde_json::Value =
            serde_json::from_slice(seen[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(sent, serde_json::json!({ "participant_id": "p-2" }));
    }

    #[test]
    fn the_moderation_calls_hit_their_routes_with_the_credential_and_body() {
        let api = Api::new(Fake::new(200, ""));
        let token = Secret::new("tok_live_9f3a");
        api.set_locked("hop#1", &token, true).unwrap();
        api.mute("hop#1", &token, "p-2").unwrap();
        api.release("hop#1", &token, "p-2").unwrap();
        api.remove("hop#1", &token, "p-2").unwrap();
        api.set_host("hop#1", &token, "p-2").unwrap();
        api.set_co_host("hop#1", &token, "p-2", true).unwrap();
        api.set_share_policy("hop#1", &token, SharePolicy::HostOnly)
            .unwrap();

        let seen = api.transport().seen.lock().unwrap();
        let paths: Vec<&str> = seen.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "/api/rooms/hop%231/lock",
                "/api/rooms/hop%231/mute",
                "/api/rooms/hop%231/release",
                "/api/rooms/hop%231/remove",
                "/api/rooms/hop%231/host",
                "/api/rooms/hop%231/co-host",
                "/api/rooms/hop%231/share-policy",
            ]
        );
        for request in seen.iter() {
            assert_eq!(request.method, "POST");
            assert_eq!(request.bearer.as_deref(), Some("tok_live_9f3a"));
        }
        let body = |i: usize| -> serde_json::Value {
            serde_json::from_slice(seen[i].body.as_ref().unwrap()).unwrap()
        };
        assert_eq!(body(0), serde_json::json!({ "locked": true }));
        assert_eq!(body(1), serde_json::json!({ "participant_id": "p-2" }));
        assert_eq!(
            body(5),
            serde_json::json!({ "participant_id": "p-2", "co_host": true })
        );
        assert_eq!(body(6), serde_json::json!({ "policy": "host_only" }));
    }

    #[test]
    fn a_bodyless_stop_share_success_is_still_success() {
        // The caller does not read this answer; a 2xx with nothing in it is an
        // ended share, not a contract violation.
        let api = Api::new(Fake::new(200, ""));
        api.stop_share("hop-1", &Secret::new("tok_live_9f3a"), "p-2")
            .unwrap();
    }

    #[test]
    fn a_share_the_server_refuses_keeps_its_class() {
        // 409 = someone else is presenting; it must arrive as a refusal, not a
        // transport error, so the caller can leave its claim unresolved.
        let api = Api::new(Fake::new(409, r#"{"error":"someone else is presenting"}"#));
        let error = api
            .start_share("hop-1", &Secret::new("tok_live_9f3a"))
            .unwrap_err();
        assert!(matches!(error, ApiError::Refused(_)), "{error:?}");
    }

    #[test]
    fn the_two_session_shapes_carry_the_words_the_server_parses() {
        assert_eq!(OfferKind::Pub.as_str(), "pub");
        assert_eq!(OfferKind::Sub.as_str(), "sub");
    }

    #[test]
    fn a_request_prints_its_credential_as_redacted() {
        let request = Request {
            method: "POST",
            path: "/api/rooms/hop-1/offer".into(),
            body: None,
            bearer: Some("tok_live_9f3a".into()),
        };
        let shown = format!("{request:?}");
        assert!(!shown.contains("9f3a"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
    }

    #[test]
    fn a_credential_that_would_split_a_header_is_refused_before_connecting() {
        // Port 9 is discard: nothing listens. The refusal must come from the
        // header, not from the connect, or a hostile token would be reported as
        // a network problem.
        let transport = TcpTransport::parse("http://127.0.0.1:9").unwrap();
        let request = Request {
            method: "POST",
            path: "/api/rooms/hop-1/offer".into(),
            body: None,
            bearer: Some("tok\r\nX-Injected: 1".into()),
        };
        let error = transport.request(&request).unwrap_err();
        assert!(matches!(error, TransportError::Unsupported(_)), "{error:?}");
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
                    transition_token: None,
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

    /// Defect W-D: only the first resolved address used to be tried, so a host
    /// whose first address refuses (Windows `localhost` → `[::1]`, server on
    /// `127.0.0.1` only) failed even though a later address answered.
    #[test]
    fn a_dead_first_address_falls_through_to_the_live_one() {
        use std::net::TcpListener;
        let live = TcpListener::bind("127.0.0.1:0").expect("bind live");
        let live_addr = live.local_addr().expect("live addr");
        // Bind then release the port: it is no longer listening, so the first
        // connect must refuse and the client must move on to the second.
        let dead = TcpListener::bind("127.0.0.1:0").expect("bind dead");
        let dead_addr = dead.local_addr().expect("dead addr");
        drop(dead);

        let stream = connect_any(&[dead_addr, live_addr], Duration::from_secs(2))
            .expect("the second address is live");
        assert_eq!(stream.peer_addr().expect("peer"), live_addr);
    }

    #[test]
    fn every_dead_address_is_reported_not_just_the_first() {
        use std::net::TcpListener;
        let mut dead = Vec::new();
        for _ in 0..2 {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            dead.push(listener.local_addr().expect("addr"));
            drop(listener);
        }
        let error = connect_any(&dead, Duration::from_millis(200)).unwrap_err();
        assert!(matches!(error, TransportError::Connect(_)));
        let text = error.to_string();
        for addr in &dead {
            assert!(
                text.contains(&addr.to_string()),
                "{addr} missing from {text}"
            );
        }
    }

    /// The end-to-end half of W-D: a request to `localhost` reaches a server
    /// bound to the IPv4 loopback only, whichever family the resolver offers
    /// first.
    #[test]
    fn localhost_reaches_a_server_bound_to_ipv4_only() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            }
        });

        let transport = TcpTransport::parse(&format!("http://localhost:{port}")).expect("parse");
        let response = transport
            .request(&Request {
                method: "GET",
                path: "/api/mode".into(),
                body: None,
                bearer: None,
            })
            .expect("localhost answers");
        assert_eq!(response.status, 200);
        let _ = server.join();
    }
}
