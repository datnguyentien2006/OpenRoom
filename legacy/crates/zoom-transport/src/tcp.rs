//! Transport over a TCP socket.

use std::io::BufReader;
use std::net::TcpStream;

use crate::line::{LineSink, LineSource};
use crate::{FrameSink, FrameSource, Transport};

/// One end of a TCP connection carrying framed JSON.
pub struct TcpTransport {
    stream: TcpStream,
}

impl TcpTransport {
    pub fn new(stream: TcpStream) -> TcpTransport {
        // Small writes are common here; do not let Nagle delay a reply.
        let _ = stream.set_nodelay(true);
        TcpTransport { stream }
    }
}

/// Open a connection to `addr`.
pub fn connect(addr: impl std::net::ToSocketAddrs) -> std::io::Result<TcpTransport> {
    Ok(TcpTransport::new(TcpStream::connect(addr)?))
}

impl Transport for TcpTransport {
    fn split(self: Box<Self>) -> (Box<dyn FrameSource>, Box<dyn FrameSink>) {
        let TcpTransport { stream } = *self;
        let reader = stream
            .try_clone()
            .expect("the socket handle can be duplicated");
        let source = LineSource::new(BufReader::with_capacity(64 * 1024, reader));
        let sink = LineSink::new(stream);
        (Box::new(source), Box::new(sink))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use zoom_json::Json;
    use zoom_proto::{Frame, Method, Reply, Request};

    #[test]
    fn a_request_and_reply_cross_a_real_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let (mut source, mut sink) = Box::new(TcpTransport::new(stream)).split();
            match source.recv().unwrap().unwrap() {
                Frame::Request(req) => {
                    assert_eq!(req.method, Method::ListMeetings);
                    let result = Json::object([("count", Json::Int(0))]);
                    sink.send(&Frame::Reply(Reply::ok(req.id, result))).unwrap();
                }
                other => panic!("expected a request, got {other:?}"),
            }
        });

        let client = TcpStream::connect(addr).unwrap();
        let (mut source, mut sink) = Box::new(TcpTransport::new(client)).split();
        sink.send(&Frame::Request(Request::new(9, Method::ListMeetings)))
            .unwrap();
        match source.recv().unwrap().unwrap() {
            Frame::Reply(reply) => {
                assert_eq!(reply.id, 9);
                assert!(reply.is_ok());
            }
            other => panic!("expected a reply, got {other:?}"),
        }
        server.join().unwrap();
    }
}
