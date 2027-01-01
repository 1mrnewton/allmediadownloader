//! Why a plan or a fetch ended without a result.

use std::{error::Error, fmt, io, path::PathBuf, time::Duration};

use allmedia_dash::DashError;
use allmedia_hls::HlsError;
use allmedia_net::{Net, NetError, StatusCode};

use crate::queue::long_wait;

/// One piece of a stream: what a failure is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PieceId {
    /// The initialization section (`EXT-X-MAP`, or `Initialization` in a
    /// DASH manifest).
    Init,
    /// A segment, by its place in the stream counted from 0: the same
    /// number as its index in [`Fetched::segments`](crate::Fetched::segments).
    Segment(usize),
}

impl fmt::Display for PieceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init => f.write_str("the initialization section"),
            Self::Segment(index) => write!(f, "segment {index}"),
        }
    }
}

/// Why a plan or a fetch ended without a result.
///
/// Where this speaks of a playlist, a DASH manifest is meant as well, unless
/// it says otherwise.
///
/// The messages never print a link: signed links are secrets, and messages
/// end up in logs. The link is still there for a caller that wants it, in
/// the [`NetError`] some variants carry.
#[derive(Debug)]
#[non_exhaustive]
pub enum StreamError {
    /// A link is not `http` or `https`: the caller's own when `piece` is
    /// `None`, otherwise a piece's.
    BadLink {
        /// The piece whose link it is.
        piece: Option<PieceId>,
    },
    /// A request header cannot be sent as written. The text names it.
    BadHeader(String),
    /// The playlist could not be fetched.
    Net(NetError),
    /// The playlist was fetched and cannot be read.
    Playlist(HlsError),
    /// The DASH manifest was fetched and cannot be read.
    Manifest(DashError),
    /// The DASH manifest has no track to fetch by this id.
    Track {
        /// The id that was asked for: at most 64 characters of it, and no
        /// control characters.
        track: String,
        /// Why there is none.
        reason: &'static str,
    },
    /// The DASH manifest gives a piece a link that cannot be used. No piece
    /// was asked for.
    PieceLink {
        /// The piece whose link it is.
        piece: PieceId,
        /// What is wrong with it.
        cause: DashError,
    },
    /// The playlist is longer than [`Limits::max_playlist_bytes`].
    ///
    /// [`Limits::max_playlist_bytes`]: crate::Limits::max_playlist_bytes
    PlaylistTooLarge {
        /// The limit that was passed, in bytes.
        limit: u64,
    },
    /// A link is longer than [`Limits::max_link_bytes`]: the playlist's own
    /// address, as given or after redirects, when `piece` is `None`,
    /// otherwise a piece's or that of its key.
    ///
    /// [`Limits::max_link_bytes`]: crate::Limits::max_link_bytes
    LinkTooLong {
        /// The piece whose link it is.
        piece: Option<PieceId>,
        /// The limit that was passed, in bytes.
        limit: usize,
    },
    /// A link in the playlist's text is longer than
    /// [`Limits::max_link_bytes`] as it stands there. The playlist was not
    /// parsed.
    ///
    /// [`Limits::max_link_bytes`]: crate::Limits::max_link_bytes
    PlaylistLinkTooLong {
        /// The line the link is on, counted from 1.
        line: usize,
        /// The limit that was passed, in bytes.
        limit: usize,
    },
    /// The playlist's text and its links, each written out in full, would
    /// take more memory than [`Limits::max_resolved_bytes`]. An HLS playlist
    /// was not parsed. Of a DASH manifest, the reading stopped there, or the
    /// list of the track's pieces was not made to its end.
    ///
    /// [`Limits::max_resolved_bytes`]: crate::Limits::max_resolved_bytes
    LinksTooLarge {
        /// The limit that was passed, in bytes.
        limit: u64,
    },
    /// The playlist has more segments than [`Limits::max_segments`].
    ///
    /// [`Limits::max_segments`]: crate::Limits::max_segments
    TooManySegments {
        /// The limit that was passed.
        limit: usize,
    },
    /// [`fetch`](crate::fetch) was given a master playlist. Plan it and
    /// fetch one of its variants.
    NotMediaPlaylist,
    /// The playlist is complete and lists no segment.
    NoSegments,
    /// The stream is still running: the playlist has no `EXT-X-ENDLIST`, or
    /// the manifest is a live one or does not say where the stream ends.
    Live,
    /// The stream is encrypted the ordinary way (`METHOD=AES-128`) and no
    /// [`Decryptor`](crate::Decryptor) was given.
    Encrypted,
    /// A DRM system holds the key. Nothing is downloaded.
    Drm {
        /// The system's name, or the key format or method that gave it away:
        /// at most 64 characters, and no control characters.
        system: String,
    },
    /// The playlist is well formed and asks for something this crate does
    /// not do yet. The text says what.
    Unsupported(&'static str),
    /// The server refused with 401, 403 or 410: a signed link has run out.
    /// Planning again gives fresh links, and a fetch into the same folder
    /// then downloads only what is missing, if both fetches were told what
    /// the stream is ([`StreamRequest::identity`]).
    ///
    /// [`StreamRequest::identity`]: crate::StreamRequest::identity
    Expired {
        /// The piece that was refused, or `None` for the playlist itself.
        piece: Option<PieceId>,
        /// The status the server answered with.
        status: u16,
        /// The answer, with the link that was refused in full
        /// ([`NetError::url`]): it tells whose server this was, and so whose
        /// login. `None` when no server has said it.
        answer: Option<NetError>,
    },
    /// A server wants to be left alone for now: one of the playlist, of a
    /// piece or of a key. It answered with 429 Too Many Requests, or asked with
    /// any temporary refusal for a longer wait than
    /// [`Net::sits_out`](allmedia_net::Net::sits_out) allows. What is complete
    /// stays in the folder for the next fetch.
    RateLimited {
        /// How long the server wants to be left alone, from the moment of this
        /// error. Its own figure, or a year if that is longer still. `None` if
        /// it named no time, or only short ones that led to nothing.
        wait: Option<Duration>,
        /// What it answered. [`NetError::url`] is only the server's address,
        /// not the link that was asked for.
        answer: NetError,
    },
    /// A piece could not be downloaded. The pieces already complete stay in
    /// the folder for the next fetch.
    Piece {
        /// Which piece.
        piece: PieceId,
        /// How many times it was asked for.
        tries: u32,
        /// What went wrong the last time.
        cause: PieceError,
    },
    /// The index of a DASH file, which says where its segments are, could
    /// not be downloaded. The pieces already complete stay in the folder for
    /// the next fetch.
    Index {
        /// How many times it was asked for.
        tries: u32,
        /// What went wrong the last time.
        cause: PieceError,
    },
    /// More bytes than a limit allows: [`Limits::max_piece_bytes`] for the
    /// byte range a playlist declares for `piece`, or
    /// [`Limits::max_total_bytes`] for the whole stream when `piece` is
    /// `None`.
    ///
    /// [`Limits::max_piece_bytes`]: crate::Limits::max_piece_bytes
    /// [`Limits::max_total_bytes`]: crate::Limits::max_total_bytes
    TooLarge {
        /// The piece that is too large, or `None` for the stream as a whole.
        piece: Option<PieceId>,
        /// The limit that was passed, in bytes.
        limit: u64,
    },
    /// A file or the folder could not be read or written.
    Io {
        /// The file or folder.
        path: PathBuf,
        /// What the system said.
        source: io::Error,
    },
    /// The disk has no room for the stream, by what the
    /// [`Room`](crate::Room) of the fetch says.
    NoRoom {
        /// Bytes the rest of the download needs.
        needed: u64,
        /// Bytes that are free.
        free: u64,
    },
    /// Another fetch is writing into the folder, in this process or in
    /// another one. Nothing was changed.
    Busy {
        /// The folder.
        folder: PathBuf,
    },
    /// The caller cancelled the fetch. Nothing is made or locked any more.
    ///
    /// Complete pieces of the stream stay in the folder. If there are none,
    /// the fetch leaves nothing of its own, neither files nor a folder it
    /// made. Two things can be left all the same: an empty folder, when
    /// several fetches started on a missing one at the same moment, and the
    /// files of another stream that were there before, but without the state
    /// file that listed them.
    Cancelled,
}

/// What went wrong with one piece.
#[derive(Debug)]
#[non_exhaustive]
pub enum PieceError {
    /// The server answered with this status, after the client's own
    /// retries. Also a status that is no error and brings no piece, such as
    /// 204: the file comes with 200, a part of it with 206.
    Status(u16),
    /// The server answered with no bytes at all. No piece is empty.
    Empty,
    /// The connection could not be made, or broke while the piece arrived.
    Transport(NetError),
    /// The piece ended before all of it had arrived.
    Short {
        /// How many bytes the piece has.
        expected: u64,
        /// How many arrived.
        received: u64,
    },
    /// The server sent more than the piece may have: more than its byte
    /// range, or more than [`Limits::max_piece_bytes`]. The download
    /// stopped there.
    ///
    /// [`Limits::max_piece_bytes`]: crate::Limits::max_piece_bytes
    TooLarge {
        /// The most the piece may have, in bytes.
        limit: u64,
    },
    /// The server did not answer the byte range that was asked for. The
    /// text says how.
    Range(&'static str),
    /// A web page came where a manifest names a whole media file: the link
    /// leads to a folder, or the server shows a page for what is gone.
    WebPage,
    /// The [`Decryptor`](crate::Decryptor) failed on the piece. When it was
    /// the disk that failed [`Aes128`](crate::aes::Aes128), the fetch ends
    /// with [`StreamError::Io`] instead.
    Decrypt(Box<dyn Error + Send + Sync>),
}

impl StreamError {
    /// [`StreamError::Expired`], for a link that was refused with `answer`.
    pub(crate) fn expired(piece: Option<PieceId>, answer: NetError) -> Self {
        Self::Expired {
            piece,
            status: answer.status().map_or(0, |status| status.as_u16()),
            answer: Some(answer),
        }
    }

    /// The end for a request that is not repeated any more: as
    /// [`StreamError::RateLimited`], if that is what `error` says. Otherwise
    /// `error` comes back.
    pub(crate) fn rate_limited(net: &Net, error: NetError) -> Result<Self, NetError> {
        let wait = long_wait(net, &error);
        if wait.is_none() && error.status() != Some(StatusCode::TOO_MANY_REQUESTS) {
            return Err(error);
        }
        Ok(Self::RateLimited {
            wait,
            answer: server_only(&error),
        })
    }

    /// True for [`StreamError::Expired`]: the caller should plan again and
    /// fetch into the same folder.
    pub fn is_expired(&self) -> bool {
        matches!(self, Self::Expired { .. })
    }

    /// The piece the error is about, when it is about one.
    pub fn piece(&self) -> Option<PieceId> {
        match self {
            Self::Piece { piece, .. } | Self::PieceLink { piece, .. } => Some(*piece),
            Self::BadLink { piece }
            | Self::LinkTooLong { piece, .. }
            | Self::Expired { piece, .. }
            | Self::TooLarge { piece, .. } => *piece,
            _ => None,
        }
    }

    /// DRM, with what the playlist or manifest calls the system. That name is
    /// text from a server and ends up in messages and logs.
    pub(crate) fn drm(system: &impl fmt::Display) -> Self {
        Self::Drm {
            system: system_name(system),
        }
    }

    /// `id` comes from the caller, who has it from a manifest.
    pub(crate) fn track(id: &str, reason: &'static str) -> Self {
        Self::Track {
            track: plain(id),
            reason,
        }
    }

    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

/// An answer with an error status, without the link that was asked for: that
/// can be a secret, and whose server it was is all there is to tell.
///
/// A failure of any other kind has no status. It is none that says to wait.
pub(crate) fn server_only(error: &NetError) -> NetError {
    let mut url = error.url().cloned();
    if let Some(url) = &mut url {
        url.set_path("");
        url.set_query(None);
        url.set_fragment(None);
        // Fails for an address without a host, which has neither.
        let _ = url.set_username("").and_then(|()| url.set_password(None));
    }
    match (error.status(), url) {
        (Some(status), Some(url)) => NetError::Status {
            status,
            url: Box::new(url),
            retry_after: error.retry_after(),
        },
        _ => NetError::Config("no answer".to_owned()),
    }
}

/// Says that the server behind `answer` turns requests away.
pub(crate) fn limits(f: &mut fmt::Formatter<'_>, answer: &NetError) -> fmt::Result {
    let host = answer.url().and_then(|url| url.host_str());
    let host = host.unwrap_or("the server");
    match answer.status() {
        Some(StatusCode::TOO_MANY_REQUESTS) | None => write!(f, "{host} is limiting downloads"),
        Some(status) => write!(
            f,
            "{host} is too busy for now (it answered {})",
            status.as_u16()
        ),
    }
}

/// The longest a name from a server may be in a message, in characters.
const MAX_NAME_CHARS: usize = 64;

/// What a DRM system is called in messages.
pub(crate) fn system_name(system: &impl fmt::Display) -> String {
    let name = plain(&system.to_string());
    if name.trim().is_empty() {
        return "a system not named".to_owned();
    }
    name
}

/// A name from a server, fit for a message: no control characters, and cut
/// when it is long.
fn plain(name: &str) -> String {
    let signs = name.chars().filter(|sign| !sign.is_control());
    signs.take(MAX_NAME_CHARS).collect()
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadLink { piece: None } => f.write_str("the playlist link is not http or https"),
            Self::BadLink { piece: Some(piece) } => {
                write!(f, "the link of {piece} is not http or https")
            }
            Self::BadHeader(what) => write!(f, "a request header cannot be sent: {what}"),
            Self::Net(error) => match error.status() {
                Some(status) => write!(f, "the playlist could not be fetched: {status}"),
                None => f.write_str("the playlist could not be fetched: network error"),
            },
            Self::Playlist(error) => write!(f, "the playlist cannot be read: {error}"),
            Self::Manifest(error) => write!(f, "the manifest cannot be read: {error}"),
            Self::Track { track, reason } => {
                write!(f, "track \"{track}\" cannot be downloaded: {reason}")
            }
            Self::PieceLink { piece, cause } => {
                write!(f, "the link of {piece} cannot be used: {cause}")
            }
            Self::PlaylistTooLarge { limit } => {
                write!(f, "the playlist is larger than {limit} bytes")
            }
            Self::LinkTooLong { piece: None, limit } => {
                write!(f, "the playlist's address is longer than {limit} bytes")
            }
            Self::LinkTooLong {
                piece: Some(piece),
                limit,
            } => write!(
                f,
                "the link of {piece} or of its key is longer than {limit} bytes"
            ),
            Self::PlaylistLinkTooLong { line, limit } => write!(
                f,
                "the link on line {line} of the playlist is longer than {limit} bytes"
            ),
            Self::LinksTooLarge { limit } => write!(
                f,
                "the playlist's text and links, written out in full, take more than {limit} bytes"
            ),
            Self::TooManySegments { limit } => {
                write!(f, "the playlist has more than {limit} segments")
            }
            Self::NotMediaPlaylist => {
                f.write_str("this is a master playlist: plan it and fetch one of its variants")
            }
            Self::NoSegments => f.write_str("the playlist lists no segment"),
            Self::Live => f.write_str("live streams aren't supported yet"),
            Self::Encrypted => f.write_str("encrypted streams aren't supported yet"),
            Self::Drm { system } => {
                write!(
                    f,
                    "the stream is protected by DRM ({system}) and cannot be downloaded"
                )
            }
            Self::Unsupported(what) => write!(f, "not supported yet: {what}"),
            Self::Expired {
                piece: None,
                status,
                ..
            } => {
                write!(f, "the playlist link has expired (status {status})")
            }
            Self::Expired {
                piece: Some(piece),
                status,
                ..
            } => write!(f, "the link of {piece} has expired (status {status})"),
            Self::RateLimited { answer, .. } => limits(f, answer),
            Self::Piece {
                piece,
                tries,
                cause,
            } => {
                let times = if *tries == 1 { "try" } else { "tries" };
                write!(
                    f,
                    "{piece} could not be downloaded after {tries} {times}: {cause}"
                )
            }
            Self::Index { tries, cause } => {
                let times = if *tries == 1 { "try" } else { "tries" };
                write!(
                    f,
                    "the segment index could not be downloaded after {tries} {times}: {cause}"
                )
            }
            Self::TooLarge {
                piece: Some(piece),
                limit,
            } => write!(f, "{piece} is declared larger than {limit} bytes"),
            Self::TooLarge { piece: None, limit } => {
                write!(f, "the stream is larger than {limit} bytes")
            }
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::NoRoom { needed, free } => write!(
                f,
                "the disk is full: {needed} bytes are needed and {free} are free"
            ),
            Self::Busy { folder } => {
                write!(f, "{}: another download is using it", folder.display())
            }
            Self::Cancelled => f.write_str("the fetch was cancelled"),
        }
    }
}

impl Error for StreamError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Net(error) | Self::RateLimited { answer: error, .. } => Some(error),
            Self::Playlist(error) => Some(error),
            Self::Manifest(error) | Self::PieceLink { cause: error, .. } => Some(error),
            Self::Piece { cause, .. } | Self::Index { cause, .. } => Some(cause),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl fmt::Display for PieceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status(status) => write!(f, "the server answered {status}"),
            Self::Empty => f.write_str("the server sent no bytes"),
            Self::Transport(_) => f.write_str("the connection failed"),
            Self::Short { expected, received } => {
                write!(f, "{received} of {expected} bytes arrived")
            }
            Self::TooLarge { limit } => {
                write!(f, "the server sent more than the {limit} bytes it may have")
            }
            Self::Range(how) => write!(f, "the byte range was not answered: {how}"),
            Self::WebPage => f.write_str("the server sent a web page, not a media file"),
            Self::Decrypt(error) => write!(f, "it could not be decrypted: {error}"),
        }
    }
}

impl Error for PieceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::Decrypt(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusals_say_what_the_brief_asks() {
        assert_eq!(
            StreamError::Live.to_string(),
            "live streams aren't supported yet"
        );
        assert_eq!(
            StreamError::Encrypted.to_string(),
            "encrypted streams aren't supported yet"
        );
        let drm = StreamError::Drm {
            system: "FairPlay".to_owned(),
        };
        assert_eq!(
            drm.to_string(),
            "the stream is protected by DRM (FairPlay) and cannot be downloaded"
        );
    }

    #[test]
    fn a_drm_systems_name_is_short_and_plain() {
        let name = |text: &str| match StreamError::drm(&text) {
            StreamError::Drm { system } => system,
            other => panic!("expected a DRM error, got {other:?}"),
        };
        assert_eq!(name("com.example.drm"), "com.example.drm");
        assert_eq!(name("a\u{1b}[31m\r\nb\u{0}c\u{85}"), "a[31mbc");
        // Counted in characters, and never cut inside one.
        assert_eq!(name(&"\u{fc}".repeat(1000)), "\u{fc}".repeat(64));
        assert_eq!(name(&format!("{}x", "\u{7}".repeat(100))), "x");
        assert_eq!(name("\u{7} \u{7}"), "a system not named");
    }

    #[test]
    fn a_failed_piece_is_named_with_its_number() {
        let error = StreamError::Piece {
            piece: PieceId::Segment(17),
            tries: 4,
            cause: PieceError::Status(404),
        };
        assert_eq!(
            error.to_string(),
            "segment 17 could not be downloaded after 4 tries: the server answered 404"
        );
        assert_eq!(error.piece(), Some(PieceId::Segment(17)));
        assert!(!error.is_expired());
    }

    #[test]
    fn an_expired_link_says_so_and_can_be_told_apart() {
        let link = "https://me:hunter2@cdn.example/init.mp4?token=s3cr3t";
        let answer = NetError::Status {
            status: allmedia_net::StatusCode::FORBIDDEN,
            url: Box::new(link.parse().unwrap()),
            retry_after: None,
        };
        let error = StreamError::expired(Some(PieceId::Init), answer);
        assert!(error.is_expired());
        // The link is there for who asks for it, and in no message.
        match &error {
            StreamError::Expired {
                answer: Some(answer),
                ..
            } => assert_eq!(answer.url().unwrap().as_str(), link),
            other => panic!("expected an answer in {other:?}"),
        }
        let debug = format!("{error:?}");
        assert!(
            !debug.contains("hunter2") && !debug.contains("s3cr3t"),
            "{debug}"
        );
        assert_eq!(
            error.to_string(),
            "the link of the initialization section has expired (status 403)"
        );
    }

    #[test]
    fn is_a_std_error_that_can_cross_threads() {
        let boxed: Box<dyn Error + Send + Sync> = Box::new(StreamError::Cancelled);
        assert_eq!(boxed.to_string(), "the fetch was cancelled");
    }
}
