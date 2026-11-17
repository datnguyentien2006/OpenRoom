//! Newline-delimited JSON framing over an arbitrary reader and writer.

use std::io::{self, BufRead, Write};

use zoom_proto::Frame;

use crate::{FrameSink, FrameSource};

/// The largest frame this transport will accept, so a peer cannot make the
/// process allocate without bound by never sending a newline.
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Read frames from a buffered reader.
pub struct LineSource<R: BufRead + Send> {
    reader: R,
}

impl<R: BufRead + Send> LineSource<R> {
    pub fn new(reader: R) -> LineSource<R> {
        LineSource { reader }
    }

    /// Read one line, without its terminator.
    fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut buf = Vec::new();
        let read = self.reader.read_until(b'\n', &mut buf)?;
        if read == 0 {
            return Ok(None);
        }
        if buf.len() > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame exceeds the maximum size",
            ));
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        let text = String::from_utf8(buf)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame is not valid UTF-8"))?;
        Ok(Some(text))
    }
}

impl<R: BufRead + Send> FrameSource for LineSource<R> {
    fn recv(&mut self) -> io::Result<Option<Frame>> {
        // Blank lines are keepalives, not frames; skip them.
        loop {
            match self.read_line()? {
                None => return Ok(None),
                Some(text) if text.trim().is_empty() => continue,
                Some(text) => {
                    return Frame::parse(&text)
                        .map(Some)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()));
                }
            }
        }
    }
}

/// Write frames to a writer.
pub struct LineSink<W: Write + Send> {
    writer: W,
}

impl<W: Write + Send> LineSink<W> {
    pub fn new(writer: W) -> LineSink<W> {
        LineSink { writer }
    }
}

impl<W: Write + Send> FrameSink for LineSink<W> {
    fn send(&mut self, frame: &Frame) -> io::Result<()> {
        let mut line = frame.encode().into_bytes();
        // A JSON encoder escapes control characters, so the payload never holds
        // a raw newline; appending one terminates exactly this frame.
        line.push(b'\n');
        self.writer.write_all(&line)?;
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zoom_proto::{Method, Request};

    #[test]
    fn frames_round_trip_through_lines() {
        let mut out = Vec::new();
        {
            let mut sink = LineSink::new(&mut out);
            sink.send(&Frame::Request(Request::new(1, Method::ListMeetings)))
                .unwrap();
        }
        let mut source = LineSource::new(Cursor::new(out));
        let frame = source.recv().unwrap().unwrap();
        assert_eq!(frame, Frame::Request(Request::new(1, Method::ListMeetings)));
        assert!(source.recv().unwrap().is_none());
    }

    #[test]
    fn blank_lines_are_skipped_and_crlf_is_tolerated() {
        let body = "\r\n\n{\"id\":1,\"method\":\"list_meetings\",\"params\":{}}\n";
        let mut source = LineSource::new(Cursor::new(body.as_bytes().to_vec()));
        assert!(matches!(source.recv().unwrap(), Some(Frame::Request(_))));
        assert!(source.recv().unwrap().is_none());
    }

    #[test]
    fn a_malformed_line_is_an_error_not_a_panic() {
        let mut source = LineSource::new(Cursor::new(b"{not json}\n".to_vec()));
        let err = source.recv().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn an_oversized_frame_is_rejected() {
        let mut big = vec![b'x'; MAX_FRAME_BYTES + 10];
        big.push(b'\n');
        let mut source = LineSource::new(Cursor::new(big));
        assert!(source.recv().is_err());
    }
}
