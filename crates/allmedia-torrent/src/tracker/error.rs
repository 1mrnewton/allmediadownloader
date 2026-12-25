//! What can go wrong between a client and a tracker.

use std::fmt;
use std::time::Duration;

use super::{MAX_SCRAPE_HASHES, TrackerName};
use crate::{NoRandomBytes, bencode};

/// Why an announce or a scrape gave no answer.
///
/// The type is the same with and without the `net` feature. The kinds that
/// only the networking half produces hold text and codes instead of the
/// error values of other crates, so an error can be cloned, compared and
/// kept.
///
/// Neither the messages nor the `Debug` output hold the path or the query of
/// a tracker link. The one text that comes from outside is the reason in
/// [`Failure`](Self::Failure): the readers give it as the tracker wrote it,
/// and the `Announcer` takes out what it repeats of the link.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The tracker link is of a kind this crate does not speak (anything but
    /// `http`, `https` and `udp`), a UDP link without a port, or no link at
    /// all.
    UnsupportedLink(TrackerName),
    /// The link does not follow the convention that turns an announce link
    /// into a scrape link: its last path segment does not begin with
    /// `announce`.
    NoScrape(TrackerName),
    /// A scrape for no info-hash, or for more than [`MAX_SCRAPE_HASHES`].
    /// Holds how many were given.
    HashCount(usize),
    /// The HTTP reply is not bencode.
    Bencode(bencode::Error),
    /// The reply is readable but not shaped like a tracker's reply. Says
    /// what is wrong.
    Malformed(&'static str),
    /// A compact peer list whose length is not a whole number of entries.
    CompactLength {
        /// The length of the list in bytes.
        length: usize,
        /// The size of one entry: 6 for IPv4, 18 for IPv6.
        entry: usize,
    },
    /// A UDP packet shorter than its kind allows.
    Truncated {
        /// The least number of bytes a packet of this kind has.
        needed: usize,
        /// The number of bytes that came.
        found: usize,
    },
    /// A UDP packet with an action number that does not exist, or one that
    /// cannot stand where it stands. Holds the number.
    Action(u32),
    /// A UDP reply that answers another request than the one that is open.
    TransactionId {
        /// The transaction id of the open request.
        expected: u32,
        /// The transaction id in the packet.
        found: u32,
    },
    /// A UDP connect request that does not start with the protocol's magic
    /// number. Holds what stood there.
    ProtocolId(u64),
    /// The tracker answered and refused. Holds its reason, shortened if it
    /// is long.
    Failure(String),
    /// No answer came in the time allowed.
    TimedOut,
    /// See [`NoRandomBytes`].
    NoRandomBytes,
    /// There is no tracker to ask: the torrent names none.
    NoTrackers,
    /// The tracker asked not to hear from this client yet. Nothing was sent.
    /// Holds how long there is to wait.
    TooSoon(Duration),
    /// The time was up before it was this tracker's turn. Nothing was sent to
    /// it. Only found within [`AllFailed`](Self::AllFailed).
    NotAsked,
    /// No tracker gave an answer. Holds each of them with its error, in the
    /// order of the tiers. Those the time was too short for are among them,
    /// with [`NotAsked`](Self::NotAsked).
    AllFailed(Vec<(TrackerName, Error)>),
    /// The server behind an HTTP tracker link answered with this status,
    /// which is not a success, and with nothing a tracker would say.
    Status(u16),
    /// The HTTP request failed: no connection, or a broken transfer. Says
    /// why.
    Http(String),
    /// The HTTP reply is longer than a tracker's reply may be. Holds the
    /// limit in bytes.
    TooLarge(usize),
    /// A UDP socket or the name lookup failed.
    Io {
        /// The kind of failure.
        kind: std::io::ErrorKind,
        /// The error in words.
        message: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedLink(tracker) => {
                write!(f, "not a tracker link that can be used: {tracker}")
            }
            Self::NoScrape(tracker) => write!(f, "the tracker has no scrape link: {tracker}"),
            Self::HashCount(count) => write!(
                f,
                "a scrape is for 1 to {MAX_SCRAPE_HASHES} info-hashes, not for {count}"
            ),
            Self::Bencode(error) => write!(f, "the tracker's reply is unreadable: {error}"),
            Self::Malformed(what) => write!(f, "the tracker's reply is malformed: {what}"),
            Self::CompactLength { length, entry } => write!(
                f,
                "a peer list of {length} bytes is not a whole number of {entry}-byte entries"
            ),
            Self::Truncated { needed, found } => write!(
                f,
                "a packet of {found} bytes where at least {needed} are needed"
            ),
            Self::Action(action) => write!(f, "a packet with the unexpected action {action}"),
            Self::TransactionId { expected, found } => write!(
                f,
                "a reply to transaction {found:#010x}, not to {expected:#010x}"
            ),
            Self::ProtocolId(found) => {
                write!(f, "a connect request that starts with {found:#x}")
            }
            Self::Failure(reason) => write!(f, "the tracker refused: {reason}"),
            Self::TimedOut => f.write_str("the tracker did not answer in time"),
            Self::NoRandomBytes => NoRandomBytes.fmt(f),
            Self::NoTrackers => f.write_str("the torrent names no tracker"),
            Self::TooSoon(wait) => write!(
                f,
                "the tracker wants no announce for another {} seconds",
                wait.as_secs_f64().ceil()
            ),
            Self::NotAsked => f.write_str("not asked, because the time was up"),
            Self::AllFailed(errors) => {
                f.write_str("no tracker answered")?;
                for (index, (tracker, error)) in errors.iter().enumerate() {
                    let separator = if index == 0 { ": " } else { "; " };
                    write!(f, "{separator}{tracker}: {error}")?;
                }
                Ok(())
            }
            Self::Status(status) => write!(f, "the tracker answered with status {status}"),
            Self::Http(message) => f.write_str(message),
            Self::TooLarge(limit) => {
                write!(f, "the tracker's reply is longer than {limit} bytes")
            }
            Self::Io { message, .. } => write!(f, "network error: {message}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bencode(error) => Some(error),
            _ => None,
        }
    }
}

impl From<bencode::Error> for Error {
    fn from(error: bencode::Error) -> Self {
        Self::Bencode(error)
    }
}

impl From<NoRandomBytes> for Error {
    fn from(_: NoRandomBytes) -> Self {
        Self::NoRandomBytes
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io {
            kind: error.kind(),
            message: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_says_what_happened() {
        let nested = Error::AllFailed(vec![
            (
                TrackerName::of("http://a.example/announce"),
                Error::TimedOut,
            ),
            (
                TrackerName::of("udp://b.example:6969/announce"),
                Error::Failure("unregistered torrent".to_owned()),
            ),
            (TrackerName::of("http://c.example/"), Error::NotAsked),
        ]);
        assert_eq!(
            nested.to_string(),
            "no tracker answered: http://a.example: the tracker did not answer in time; \
             udp://b.example:6969: the tracker refused: unregistered torrent; \
             http://c.example: not asked, because the time was up"
        );
        assert_eq!(
            Error::AllFailed(Vec::new()).to_string(),
            "no tracker answered"
        );
        assert_eq!(
            Error::CompactLength {
                length: 7,
                entry: 6
            }
            .to_string(),
            "a peer list of 7 bytes is not a whole number of 6-byte entries"
        );
        assert_eq!(
            Error::TransactionId {
                expected: 1,
                found: 0xdead_beef
            }
            .to_string(),
            "a reply to transaction 0xdeadbeef, not to 0x00000001"
        );
        assert_eq!(
            Error::TooSoon(Duration::from_millis(1_500)).to_string(),
            "the tracker wants no announce for another 2 seconds"
        );
        assert_eq!(
            Error::HashCount(75).to_string(),
            "a scrape is for 1 to 74 info-hashes, not for 75"
        );
    }

    #[test]
    fn an_io_error_keeps_its_kind_and_its_words() {
        let error: Error = std::io::Error::new(std::io::ErrorKind::AddrInUse, "taken").into();
        assert_eq!(
            error,
            Error::Io {
                kind: std::io::ErrorKind::AddrInUse,
                message: "taken".to_owned()
            }
        );
        assert_eq!(error.to_string(), "network error: taken");
    }

    #[test]
    fn a_bencode_error_is_the_source() {
        let Err(inner) = bencode::decode(b"i-0e") else {
            panic!("i-0e is not bencode");
        };
        let error = Error::from(inner);
        assert!(std::error::Error::source(&error).is_some());
        assert!(std::error::Error::source(&Error::TimedOut).is_none());
    }
}
