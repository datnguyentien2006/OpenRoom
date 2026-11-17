//! The Zoom-Rust client library.
//!
//! A `Client` owns one connection. Calls are synchronous: `call` sends a request
//! and waits for the reply with the matching id, stashing any events that arrive
//! in the meantime. Events are therefore never lost, and a caller can drain them
//! with [`Client::pending_events`] or wait for one with [`Client::poll_event`].
//!
//! Typed methods layered on top (`register`, `join_meeting`, `send_chat`, ...) let
//! callers work with `Meeting`, `Participant` and the rest rather than raw JSON.

mod api;

pub use api::{by_name, by_user};

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

use zoom_json::Json;
use zoom_proto::{Frame, Method, ProtoError, Request};
use zoom_transport::{FrameSink, Transport};

pub use zoom_core::chat::ChatTarget;
pub use zoom_proto::{Event, ParticipantRef};

/// A connection to a Zoom-Rust server.
pub struct Client {
    sink: Box<dyn FrameSink>,
    incoming: Receiver<Frame>,
    next_id: u64,
    events: Vec<Event>,
    reader: JoinHandle<()>,
}

impl Client {
    /// Wrap a transport in a client, starting its reader thread.
    pub fn connect(transport: Box<dyn Transport>) -> Client {
        let (mut source, sink) = transport.split();
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            while let Ok(Some(frame)) = source.recv() {
                if tx.send(frame).is_err() {
                    break;
                }
            }
        });
        Client {
            sink,
            incoming: rx,
            next_id: 1,
            events: Vec::new(),
            reader,
        }
    }

    /// Send a method and wait for its reply. Any events seen while waiting are
    /// queued rather than dropped.
    pub fn call(&mut self, method: Method) -> Result<Json, ProtoError> {
        let id = self.next_id;
        self.next_id += 1;
        self.sink
            .send(&Frame::Request(Request::new(id, method)))
            .map_err(|e| ProtoError::decode(format!("cannot send the request: {e}")))?;
        loop {
            match self.incoming.recv() {
                Ok(Frame::Reply(reply)) if reply.id == id => return reply.result,
                // A reply to an older call: ignore, it has already been handled.
                Ok(Frame::Reply(_)) => continue,
                Ok(Frame::Event(event)) => self.events.push(event),
                // A server never sends a request down this pipe; if one arrives
                // the peer is not speaking this protocol.
                Ok(Frame::Request(_)) => {
                    return Err(ProtoError::decode(
                        "the server sent a request on a client connection",
                    ))
                }
                Err(_) => return Err(ProtoError::decode("the connection closed")),
            }
        }
    }

    /// Drain the events received so far, oldest first.
    pub fn pending_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Wait up to `timeout` for an event.
    pub fn poll_event(&mut self, timeout: Duration) -> Option<Event> {
        if !self.events.is_empty() {
            return Some(self.events.remove(0));
        }
        match self.incoming.recv_timeout(timeout) {
            Ok(Frame::Event(event)) => Some(event),
            // A late reply with no caller waiting is not an event.
            Ok(_) => None,
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Send `goodbye`, close the connection, and wait for the reader to stop.
    pub fn close(self) {
        let Client {
            mut sink,
            reader,
            next_id,
            ..
        } = self;
        let _ = sink.send(&Frame::Request(Request::new(next_id, Method::Goodbye)));
        // Dropping the sink lets the server see end of stream, which makes the
        // reader return rather than wait for a frame that will never come.
        drop(sink);
        let _ = reader.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zoom_proto::Frame;
    use zoom_transport::memory_pair;

    /// A trivial server: replies to `whoami` with a fixed error and emits one
    /// event before the reply, so the client's stashing is exercised.
    fn echo_server() -> zoom_transport::MemoryTransport {
        let (client, server) = memory_pair();
        std::thread::spawn(move || {
            let (mut source, mut sink) = Box::new(server).split();
            if let Ok(Some(Frame::Request(req))) = source.recv() {
                send_event(&mut sink, "first");
                let _ = sink.send(&Frame::Reply(zoom_proto::Reply::error(
                    req.id,
                    ProtoError::remote("forbidden", "sign in first"),
                )));
            }
        });
        client
    }

    fn send_event(sink: &mut Box<dyn zoom_transport::FrameSink>, message: &str) {
        let _ = sink.send(&Frame::Event(Event::Notice {
            message: message.to_string(),
        }));
    }

    #[test]
    fn a_call_stashes_events_and_returns_the_matching_error() {
        let mut client = Client::connect(Box::new(echo_server()));
        let err = client.call(Method::WhoAmI).unwrap_err();
        assert_eq!(err.code(), "forbidden");
        let events = client.pending_events();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            Event::Notice {
                message: "first".into()
            }
        );
    }

    #[test]
    fn a_call_on_a_closed_connection_fails_cleanly() {
        let (client, server) = memory_pair();
        drop(server);
        let mut client = Client::connect(Box::new(client));
        assert!(client.call(Method::ListMeetings).is_err());
    }
}
