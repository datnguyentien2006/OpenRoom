//! The room socket's handshake, against a WebSocket server this test runs.
//!
//! The seat is the one client piece whose failure mode is "403 on every later
//! call": if the handshake does not offer the family protocol and the credential
//! exactly as the server's adapter reads them, `POST /join` keeps working and
//! everything after it is refused. Nothing about that is visible in a unit test
//! of the URL, so this test stands up a real WebSocket handshake with the same
//! crate the client uses and asserts on the bytes the server sees — and then on
//! the seat's own answer when the server hangs up.
//!
//! It is deliberately not `openroomd`: the client must not link the server
//! (ADR-0023), and a mock handshake pins the contract without one.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tungstenite::handshake::server::{Request, Response};
use tungstenite::http::HeaderValue;
use tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;

use openroom_client_core::secret::Secret;
use openroom_client_media::seat::{Seat, SeatError};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    (listener, format!("http://{addr}"))
}

// tungstenite's handshake callback returns `Result<Response, ErrorResponse>`,
// and `ErrorResponse` carries the whole response body; the size is the crate's
// shape, not something this test builds, so the lint is silenced here rather
// than worked around with a box the API would not accept.
#[allow(clippy::result_large_err)]
#[test]
fn the_seat_offers_the_family_protocol_and_the_credential_as_the_server_reads_them() {
    let (listener, base) = listener();
    let (header_tx, header_rx) = mpsc::channel::<String>();

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("timeout");
        let mut socket = tungstenite::accept_hdr(stream, |req: &Request, mut res: Response| {
            let offered = req
                .headers()
                .get(SEC_WEBSOCKET_PROTOCOL)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let _ = header_tx.send(offered);
            // The server the client ships against answers the family protocol.
            // tungstenite refuses a handshake where the server selected none of
            // the offered names, so the mock has the same duty as the real one.
            res.headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("or.v1"));
            Ok(res)
        })
        .expect("the handshake completed");

        // Hold the connection briefly, then hang up, so the seat has a close to
        // observe rather than a timeout that looks identical to a quiet room.
        thread::sleep(Duration::from_millis(300));
        let _ = socket.close(None);
    });

    let seat = Seat::open(&base, "hop-1", &Secret::new(TOKEN)).expect("the seat opens");
    let offered = header_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the server saw the handshake");
    // Exactly the list the server's `credential_from` splits on: the family
    // first, then the prefixed credential.
    assert_eq!(offered, format!("or.v1, or.auth.{TOKEN}"));
    assert!(
        seat.url().ends_with("/api/rooms/hop-1/ws"),
        "{}",
        seat.url()
    );
    assert!(
        !seat.url().contains(TOKEN),
        "the credential is not in the URL"
    );

    assert!(seat.is_alive(), "a freshly seated member is alive");
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until && seat.is_alive() {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !seat.is_alive(),
        "a room socket the server closed must stop counting as a seat"
    );

    drop(seat); // joins the reader without hanging
    server.join().expect("the server thread");
}

#[test]
fn an_upgrade_the_server_refuses_is_reported_with_its_status_and_words() {
    let (listener, base) = listener();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        drain_request(&mut stream);
        let body = "join refused: not a member of this room";
        let response = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
    });

    let error = match Seat::open(&base, "hop-1", &Secret::new(TOKEN)) {
        Ok(_) => panic!("a refused upgrade must not produce a seat"),
        Err(e) => e,
    };
    match &error {
        SeatError::Refused { status, reason } => {
            assert_eq!(*status, 403);
            assert!(reason.contains("not a member of this room"), "{reason}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(error.to_string().contains("403"), "{error}");

    server.join().expect("the server thread");
}

/// Read a request head off `stream` so the client's handshake write does not
/// race the server's refusal.
fn drain_request(stream: &mut TcpStream) {
    let mut buf = [0u8; 2048];
    let _ = stream.read(&mut buf);
}
