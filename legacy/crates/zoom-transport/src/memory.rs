//! An in-memory transport pair.
//!
//! Two ends of a pipe, each of which delivers what the other end sends. This is
//! what lets the server and client run in one process: tests drive a real
//! server through the real protocol without opening a port, and the CLI's local
//! mode does the same.

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};

use zoom_proto::Frame;

use crate::{FrameSink, FrameSource, Transport};

/// One end of the in-memory pipe: it writes to `out` and reads from `inc`.
pub struct MemoryTransport {
    out: Sender<Frame>,
    inc: Receiver<Frame>,
}

impl Transport for MemoryTransport {
    fn split(self: Box<Self>) -> (Box<dyn FrameSource>, Box<dyn FrameSink>) {
        let MemoryTransport { out, inc } = *self;
        (Box::new(MemorySource { inc }), Box::new(MemorySink { out }))
    }
}

struct MemorySource {
    inc: Receiver<Frame>,
}

impl FrameSource for MemorySource {
    fn recv(&mut self) -> io::Result<Option<Frame>> {
        match self.inc.recv() {
            Ok(frame) => Ok(Some(frame)),
            // A dropped sender is a clean shutdown, the same as EOF on a socket.
            Err(_) => Ok(None),
        }
    }
}

struct MemorySink {
    out: Sender<Frame>,
}

impl FrameSink for MemorySink {
    fn send(&mut self, frame: &Frame) -> io::Result<()> {
        self.out
            .send(frame.clone())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the peer has gone away"))
    }
}

/// Create two ends of an in-memory pipe: what one sends, the other receives.
pub fn memory_pair() -> (MemoryTransport, MemoryTransport) {
    let (a_out, a_inc) = mpsc::channel();
    let (b_out, b_inc) = mpsc::channel();
    (
        MemoryTransport { out: a_out, inc: b_inc },
        MemoryTransport { out: b_out, inc: a_inc },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zoom_proto::{Method, Reply, Request};

    #[test]
    fn ends_deliver_to_each_other() {
        let (a, b) = memory_pair();
        let (mut a_in, mut a_out) = Box::new(a).split();
        let (mut b_in, mut b_out) = Box::new(b).split();

        a_out
            .send(&Frame::Request(Request::new(1, Method::ListMeetings)))
            .unwrap();
        match b_in.recv().unwrap().unwrap() {
            Frame::Request(req) => assert_eq!(req.id, 1),
            other => panic!("expected a request, got {other:?}"),
        }

        b_out
            .send(&Frame::Reply(Reply::ok(1, zoom_json::Json::empty_object())))
            .unwrap();
        assert!(matches!(a_in.recv().unwrap().unwrap(), Frame::Reply(_)));

        // Dropping one end turns the other's recv into a clean EOF.
        drop(b_out);
        drop(b_in);
        assert!(a_in.recv().unwrap().is_none());
    }
}
