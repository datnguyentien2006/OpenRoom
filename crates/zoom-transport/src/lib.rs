//! Transport for Zoom-Rust: how frames get from one process to another.
//!
//! The wire format is one JSON frame per line. A connection is split into a
//! [`FrameSource`] and a [`FrameSink`] so a server can read on one thread and
//! write on another, which is what lets it push events while it waits for the
//! next request.
//!
//! Two implementations ship here: [`TcpTransport`] over a socket, and
//! [`memory_pair`] for two ends of an in-process pipe, which is how the tests
//! and the CLI's `--local` mode drive a server without opening a port.

mod line;
mod memory;
mod tcp;

use std::io;

use zoom_proto::Frame;

pub use line::{LineSink, LineSource, MAX_FRAME_BYTES};
pub use memory::{memory_pair, MemoryTransport};
pub use tcp::{connect, TcpTransport};

/// The reading half of a connection.
pub trait FrameSource: Send {
    /// Read the next frame. `Ok(None)` is a clean end of stream.
    fn recv(&mut self) -> io::Result<Option<Frame>>;
}

/// The writing half of a connection.
pub trait FrameSink: Send {
    fn send(&mut self, frame: &Frame) -> io::Result<()>;
}

/// A bidirectional connection that can be split into its halves.
pub trait Transport: Send {
    fn split(self: Box<Self>) -> (Box<dyn FrameSource>, Box<dyn FrameSink>);
}

/// Encode a frame as a single line (no trailing newline).
pub fn encode(frame: &Frame) -> String {
    frame.encode()
}
