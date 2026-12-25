//! Decrypting streams under ordinary HLS encryption: `METHOD=AES-128`, the
//! 16 key bytes served openly from the link in the playlist.
//!
//! [`Aes128`] is the [`Decryptor`](crate::Decryptor) for such streams. This
//! is not DRM: a stream under DRM ends in
//! [`StreamError::Drm`](crate::StreamError::Drm) before a decryptor hears of
//! it, and no other method is handled here.

use std::{error::Error, fmt, io, sync::Arc};

use allmedia_hls::{AesKey, KeyError};
use allmedia_net::{NetError, NetResponse, header::CONTENT_TYPE};

use crate::PieceId;

/// The most bytes read of an answer that should be 16 bytes long. Enough to
/// tell a web page, and to count what a careless server added to a key.
const MOST_KEY_BYTES: usize = 1024;

/// Why a piece could not be decrypted.
///
/// A fetch passes it on inside
/// [`PieceError::Decrypt`](crate::PieceError::Decrypt), where a caller can
/// get it back with `downcast_ref`.
///
/// Neither the messages nor the `Debug` output hold a link or a byte of a
/// key.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Aes128Error {
    /// The link of the key is not `http` or `https`. Nothing was asked for.
    KeyLink,
    /// The server refused the key with 401, 403 or 410: the link has run
    /// out, or the headers it wants are missing.
    KeyRefused {
        /// The status the server answered with.
        status: u16,
    },
    /// The server answered the key's link with another error status.
    KeyStatus {
        /// The status the server answered with.
        status: u16,
    },
    /// The connection to the key's server could not be made, or broke.
    KeyTransport(Arc<NetError>),
    /// A web page came in place of the key, most often a login page.
    KeyWebPage,
    /// What came is not 16 bytes long.
    KeyLength {
        /// How many bytes came, or how many were read before giving up.
        length: u64,
        /// There were more than `length`, and the server did not say how
        /// many.
        more: bool,
    },
    /// The piece is no whole number of 16-byte blocks: it was cut off, or it
    /// is not encrypted this way.
    Damaged {
        /// The piece.
        piece: PieceId,
        /// Its length in bytes.
        length: u64,
    },
    /// What came out is neither padded as it should be nor media.
    WrongKey {
        /// The piece.
        piece: PieceId,
    },
    /// The piece's file could not be read or written.
    Io {
        /// The piece.
        piece: PieceId,
        /// What the system said.
        source: Arc<io::Error>,
    },
}

impl fmt::Display for Aes128Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyLink => f.write_str("the key's link is not http or https"),
            Self::KeyRefused { status } => {
                write!(f, "the server refused the key (status {status})")
            }
            Self::KeyStatus { status } => {
                write!(f, "the server answered {status} instead of the key")
            }
            Self::KeyTransport(_) => f.write_str("the connection failed while the key was fetched"),
            Self::KeyWebPage => f.write_str("the server sent a web page instead of the key"),
            Self::KeyLength { length, more } => {
                let more = if *more { "more than " } else { "" };
                write!(f, "the key has {more}{length} bytes instead of 16")
            }
            Self::Damaged { piece, length } => write!(
                f,
                "{piece} is damaged: its {length} bytes are not a multiple of 16"
            ),
            Self::WrongKey { piece } => write!(f, "the key does not fit {piece}"),
            Self::Io { piece, source } => {
                write!(f, "the file of {piece} could not be rewritten: {source}")
            }
        }
    }
}

impl Error for Aes128Error {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::KeyTransport(error) => Some(error.as_ref()),
            Self::Io { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// Reads the key out of a server's answer, and no more than
/// [`MOST_KEY_BYTES`] of it.
async fn read_key(mut response: NetResponse) -> Result<AesKey, Aes128Error> {
    let says_page = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().to_ascii_lowercase().starts_with("text/html"));
    let declared = response.content_length();
    let mut body = Vec::new();
    let mut whole = true;
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        let room = MOST_KEY_BYTES - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if chunk.len() > room {
            whole = false;
            break;
        }
    }
    AesKey::from_response(&body).map_err(|error| match error {
        KeyError::WebPage { .. } => Aes128Error::KeyWebPage,
        _ if says_page => Aes128Error::KeyWebPage,
        _ if whole => Aes128Error::KeyLength {
            length: body.len() as u64,
            more: false,
        },
        _ => Aes128Error::KeyLength {
            length: declared.unwrap_or(MOST_KEY_BYTES as u64),
            more: declared.is_none(),
        },
    })
}

/// A request for a key that ended without an answer to read.
fn refused(error: NetError) -> Aes128Error {
    let expired = error.is_link_expired();
    match error {
        NetError::Status { status, .. } => {
            let status = status.as_u16();
            if expired {
                Aes128Error::KeyRefused { status }
            } else {
                Aes128Error::KeyStatus { status }
            }
        }
        other => transport(other),
    }
}

/// A connection failure, with the link taken out of what it prints.
fn transport(error: NetError) -> Aes128Error {
    Aes128Error::KeyTransport(Arc::new(match error {
        NetError::Transport(inner) => NetError::Transport(inner.without_url()),
        other => other,
    }))
}
