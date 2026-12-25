//! Native messaging: each message is a length of 32 bits in the byte order of
//! the machine, then that many bytes of JSON.

use std::io::{self, ErrorKind, Read, Write};

/// What comes in on the stream.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    Message(Vec<u8>),
    /// Longer than it may be. Its bytes are still in the stream; see
    /// [`skip`].
    TooLong(u32),
    /// The stream ended inside a message.
    CutOff,
    End,
}

/// The next message, if it has at most `max` bytes.
pub(crate) fn read(stream: &mut impl Read, max: usize) -> io::Result<Frame> {
    let mut length = Vec::with_capacity(4);
    read_up_to(stream, 4, &mut length)?;
    let length = match <[u8; 4]>::try_from(length.as_slice()) {
        Ok(bytes) => u32::from_ne_bytes(bytes),
        Err(_) if length.is_empty() => return Ok(Frame::End),
        Err(_) => return Ok(Frame::CutOff),
    };
    if usize::try_from(length).map_or(true, |length| length > max) {
        return Ok(Frame::TooLong(length));
    }
    // Grows with what arrives, not with what was announced.
    let mut body = Vec::new();
    read_up_to(stream, length, &mut body)?;
    if body.len() < length as usize {
        return Ok(Frame::CutOff);
    }
    Ok(Frame::Message(body))
}

/// Passes over the bytes of a message that was too long, without keeping
/// them, so that the next message can be read.
pub(crate) fn skip(stream: &mut impl Read, length: u32) -> io::Result<()> {
    ended(io::copy(&mut stream.take(length.into()), &mut io::sink()))
}

fn read_up_to(stream: &mut impl Read, bytes: u32, into: &mut Vec<u8>) -> io::Result<()> {
    ended(stream.take(bytes.into()).read_to_end(into))
}

/// On Windows a pipe that the other side has closed is an error.
fn ended<T>(read: io::Result<T>) -> io::Result<()> {
    match read {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(e),
        _ => Ok(()),
    }
}

/// Writes `message` in one piece.
pub(crate) fn write(stream: &mut impl Write, message: &[u8]) -> io::Result<()> {
    let length = u32::try_from(message.len()).map_err(|_| ErrorKind::InvalidInput)?;
    let mut frame = Vec::with_capacity(4 + message.len());
    frame.extend(length.to_ne_bytes());
    frame.extend(message);
    stream.write_all(&frame)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(length: u32, body: &[u8]) -> Vec<u8> {
        [&length.to_ne_bytes(), body].concat()
    }

    #[test]
    fn messages_are_read_as_they_were_written() {
        let mut stream = Vec::new();
        for message in [&b"{}"[..], b"", b"[1]"] {
            write(&mut stream, message).unwrap();
        }
        let mut stream = stream.as_slice();
        for message in [&b"{}"[..], b"", b"[1]"] {
            let read = read(&mut stream, 3).unwrap();
            assert_eq!(read, Frame::Message(message.to_vec()));
        }
        assert_eq!(read(&mut stream, 3).unwrap(), Frame::End);
    }

    #[test]
    fn a_stream_may_end_anywhere() {
        let whole = frame(3, b"[1]");
        for end in 1..whole.len() {
            let read = read(&mut &whole[..end], 3).unwrap();
            assert_eq!(read, Frame::CutOff, "after {end} bytes");
        }
    }

    #[test]
    fn a_long_message_is_passed_over() {
        let both = [frame(4, b"1234"), frame(1, b"5")].concat();
        let mut stream = both.as_slice();
        assert_eq!(read(&mut stream, 3).unwrap(), Frame::TooLong(4));
        skip(&mut stream, 4).unwrap();
        assert_eq!(read(&mut stream, 3).unwrap(), Frame::Message(b"5".into()));
    }

    #[test]
    fn a_length_alone_reserves_nothing() {
        let mut huge = &frame(u32::MAX, b"1")[..];
        assert_eq!(read(&mut huge, 1 << 20).unwrap(), Frame::TooLong(u32::MAX));
        skip(&mut huge, u32::MAX).unwrap();
        assert_eq!(read(&mut huge, 1 << 20).unwrap(), Frame::End);
        // Allowed, and never sent.
        let mut empty = &frame(1 << 20, b"1")[..];
        assert_eq!(read(&mut empty, 1 << 20).unwrap(), Frame::CutOff);
    }

    #[test]
    fn a_failing_stream_is_an_error() {
        struct Broken(ErrorKind);
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(self.0.into())
            }
        }
        assert!(read(&mut Broken(ErrorKind::Other), 1).is_err());
        let closed = read(&mut Broken(ErrorKind::BrokenPipe), 1).unwrap();
        assert_eq!(closed, Frame::End);
    }
}
