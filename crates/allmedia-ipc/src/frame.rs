//! Messages on a stream: a length of four bytes, little-endian, then JSON.

use std::io;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::error::Category;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::request::Problem;

/// The longest message, without its length.
pub const MAX_FRAME: usize = 1024 * 1024;

#[derive(Debug)]
pub(crate) enum FrameError {
    /// The stream ended inside a frame.
    CutOff,
    TooLong(u32),
    Io(io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeError {
    NotJson,
    /// JSON, but not the message that was expected.
    Unexpected,
}

/// The next message, or `None` when the partner closed between two.
pub(crate) async fn read(
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<Option<Vec<u8>>, FrameError> {
    let mut length = Vec::with_capacity(4);
    read_up_to(stream, 4, &mut length).await?;
    let length = match <[u8; 4]>::try_from(length.as_slice()) {
        Ok(bytes) => u32::from_le_bytes(bytes),
        Err(_) if length.is_empty() => return Ok(None),
        Err(_) => return Err(FrameError::CutOff),
    };
    let expected = usize::try_from(length)
        .ok()
        .filter(|&length| length <= MAX_FRAME)
        .ok_or(FrameError::TooLong(length))?;
    // Grows with what arrives, not with what was announced.
    let mut body = Vec::new();
    read_up_to(stream, expected, &mut body).await?;
    if body.len() < expected {
        return Err(FrameError::CutOff);
    }
    Ok(Some(body))
}

async fn read_up_to(
    stream: &mut (impl AsyncRead + Unpin),
    bytes: usize,
    into: &mut Vec<u8>,
) -> Result<(), FrameError> {
    match stream.take(bytes as u64).read_to_end(into).await {
        Ok(_) => Ok(()),
        // The end of a pipe on Windows, and of a socket closed with bytes
        // still unread.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(FrameError::Io(e)),
    }
}

/// `message` as it goes over the stream.
pub(crate) fn encode(message: &impl Serialize) -> Result<Vec<u8>, Problem> {
    let mut frame = vec![0; 4];
    // Our own messages have string keys only and nothing that fails.
    serde_json::to_writer(&mut frame, message).map_err(|_| Problem::TooLarge)?;
    let length = frame.len() - 4;
    if length > MAX_FRAME {
        return Err(Problem::TooLarge);
    }
    let length = u32::try_from(length).map_err(|_| Problem::TooLarge)?;
    frame[..4].copy_from_slice(&length.to_le_bytes());
    Ok(frame)
}

pub(crate) async fn write(stream: &mut (impl AsyncWrite + Unpin), frame: &[u8]) -> io::Result<()> {
    stream.write_all(frame).await?;
    stream.flush().await
}

/// The parser's own message is dropped: it quotes what it found.
pub(crate) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, DecodeError> {
    serde_json::from_slice(body).map_err(|e| match e.classify() {
        Category::Data => DecodeError::Unexpected,
        Category::Io | Category::Syntax | Category::Eof => DecodeError::NotJson,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read_bytes(mut bytes: &[u8]) -> Result<Option<Vec<u8>>, FrameError> {
        read(&mut bytes).await
    }

    #[tokio::test]
    async fn a_frame_is_read_as_it_was_written() {
        let frame = encode(&["a", "b"]).unwrap();
        assert_eq!(&frame[..4], [9, 0, 0, 0]);
        let both = [frame.clone(), frame].concat();
        let mut stream = both.as_slice();
        for _ in 0..2 {
            assert_eq!(read(&mut stream).await.unwrap().unwrap(), br#"["a","b"]"#);
        }
        assert!(read(&mut stream).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn broken_frames_are_told_apart() {
        assert!(read_bytes(&[]).await.unwrap().is_none());
        for cut in [&[1u8, 0][..], &[2, 0, 0, 0], &[2, 0, 0, 0, b'1']] {
            assert!(matches!(read_bytes(cut).await, Err(FrameError::CutOff)));
        }
        assert!(matches!(
            read_bytes(&[0xff; 4]).await,
            Err(FrameError::TooLong(u32::MAX))
        ));
        let over = (MAX_FRAME as u32 + 1).to_le_bytes();
        assert!(matches!(
            read_bytes(&over).await,
            Err(FrameError::TooLong(_))
        ));
    }

    #[test]
    fn a_frame_has_a_largest_size() {
        // Two quotes around it.
        assert!(encode(&"a".repeat(MAX_FRAME - 2)).is_ok());
        assert_eq!(encode(&"a".repeat(MAX_FRAME - 1)), Err(Problem::TooLarge));
    }

    #[test]
    fn broken_json_and_another_message_are_told_apart() {
        assert_eq!(decode::<[u32; 1]>(b"[1"), Err(DecodeError::NotJson));
        assert_eq!(decode::<u32>(b"1 x"), Err(DecodeError::NotJson));
        assert_eq!(decode::<u32>(b"\"a\""), Err(DecodeError::Unexpected));
    }
}
