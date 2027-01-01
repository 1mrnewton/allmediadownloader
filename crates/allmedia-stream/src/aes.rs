//! Decrypting streams under ordinary HLS encryption: `METHOD=AES-128`, the
//! 16 key bytes served openly from the link in the playlist.
//!
//! [`Aes128`] is the [`Decryptor`] for such streams. This is not DRM: a
//! stream under DRM ends in [`StreamError::Drm`] before a decryptor hears of
//! it, and no other method is handled here.

use std::{
    error::Error,
    fmt,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use allmedia_hls::{AesKey, Decrypter, KeyError, Padding};
use allmedia_net::{Net, NetError, NetResponse, RetryPolicy, StatusCode, header::CONTENT_TYPE};
use url::Url;

use crate::{
    BoxFuture, Decryptor, EncryptedPiece, PieceId, StreamError, StreamRequest,
    answer::{is_busy, may_pass},
    error::server_only,
    queue::{Closed, Refused},
    request::{Sender, is_http},
};

/// The most bytes read of an answer that should be 16 bytes long. Enough to
/// tell a web page, and to count what a careless server added to a key.
const MOST_KEY_BYTES: usize = 1024;
/// The most keys held at a time. A stream that changes its key goes through
/// them in order, so only the last few are ever needed again.
const MOST_KEYS: usize = 64;
/// How much of a piece is decrypted at a time.
const CHUNK: usize = 256 * 1024;
/// The length of an AES block: every encrypted piece is a multiple of it.
const BLOCK: usize = 16;

/// The decryptor for streams under ordinary HLS encryption.
///
/// ```no_run
/// use std::{path::Path, sync::Arc};
///
/// use allmedia_net::{Net, NetConfig};
/// use allmedia_stream::{FetchOptions, StreamRequest, Url, aes::Aes128, fetch};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let net = Net::new(&NetConfig::default())?;
/// let request = StreamRequest::new(Url::parse("https://media.example/show/index.m3u8")?);
/// let options = FetchOptions {
///     decryptor: Some(Arc::new(Aes128::new(net.clone(), &request)?)),
///     ..FetchOptions::default()
/// };
/// fetch(&net, &request, Path::new("show"), &options).await?;
/// # Ok(()) }
/// ```
///
/// # Keys
///
/// A key is fetched once for each link, however many pieces are under it,
/// and with the stream's own headers: `Cookie` and `Authorization` go only
/// to the host of the [`StreamRequest`], as they do for segments. The last
/// 64 keys are held in memory, for as long as this value or a clone of it
/// lives; clones share them. A key that did not come is asked for again by
/// the next piece that needs it.
///
/// # Padding
///
/// Encrypted data ends in padding, and wrong padding is how a wrong key
/// shows. Some servers leave the padding out, so a piece whose padding is
/// wrong is accepted when what came out starts like media: an MPEG transport
/// stream, a fragmented MP4, AAC or an ID3 tag. Its last block is then kept
/// whole. Any other piece with wrong padding is
/// [`Aes128Error::WrongKey`].
///
/// One case in about 256 gets past this: noise that happens to end like
/// padding. A stream has many pieces, so a wrong key still ends its fetch.
/// The piece of noise counts as complete all the same: it stays in the
/// folder, and a later fetch with the right key does not ask for it again.
/// After [`Aes128Error::WrongKey`], start over in an empty folder.
///
/// # A key link that changes
///
/// A piece in the folder is known by its own link (or by the stream's
/// [`identity`](StreamRequest::identity)), never by the link of its key.
/// When a stream is planned again and only its key links are new, as signed
/// links are, the finished pieces stay valid: they were decrypted before
/// they got their names, and need no key any more. The pieces still missing
/// use the new link.
///
/// # On disk
///
/// The plain bytes go into a second file next to the piece, which then
/// takes the piece's name. A piece is therefore either encrypted as a whole
/// or decrypted as a whole, also after a crash.
#[derive(Clone)]
pub struct Aes128 {
    keys: Arc<Keys>,
}

impl Aes128 {
    /// A decryptor for the stream of `request`, the same one the fetch gets.
    ///
    /// # Errors
    ///
    /// [`StreamError::BadLink`] and [`StreamError::BadHeader`], when the
    /// request cannot be sent as it is.
    pub fn new(net: Net, request: &StreamRequest) -> Result<Self, StreamError> {
        Ok(Self::of(Sender::new(&net, request)?))
    }

    /// The same for a stream whose request is checked already.
    pub(crate) fn of(sender: Sender) -> Self {
        Self {
            keys: Arc::new(Keys {
                sender,
                slots: Mutex::default(),
                closed: Mutex::default(),
            }),
        }
    }

    /// The key served at `link`.
    pub(crate) async fn key(&self, link: &Url) -> Result<AesKey, Aes128Error> {
        self.keys.get(link).await
    }
}

/// Shows neither keys nor headers nor links.
impl fmt::Debug for Aes128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Aes128")
            .field("keys", &self.keys.slots().len())
            .finish_non_exhaustive()
    }
}

impl Decryptor for Aes128 {
    fn prepare<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn Error + Send + Sync>>> {
        Box::pin(async move {
            // It is held from here on.
            self.keys.get(piece.key_uri).await?;
            Ok(())
        })
    }

    fn decrypt<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn Error + Send + Sync>>> {
        Box::pin(async move {
            let key = self.keys.get(piece.key_uri).await?;
            rewrite(piece.piece, piece.path, key, piece.iv).await?;
            Ok(())
        })
    }
}

/// Why a piece could not be decrypted.
///
/// A fetch passes it on inside
/// [`PieceError::Decrypt`](crate::PieceError::Decrypt), where a caller can
/// get it back with `downcast_ref`. Only [`Aes128Error::Io`] comes out as
/// [`StreamError::Io`], like every other fault of the disk.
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
    /// The server of the key wants to be left alone for now: see
    /// [`StreamError::RateLimited`], which is how a fetch ends that gets no key
    /// for this reason.
    KeyLimited {
        /// How long the server wants to be left alone, if that is longer than
        /// the client sits out.
        wait: Option<Duration>,
        /// What it answered. [`NetError::url`] is only the server's address.
        answer: Arc<NetError>,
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
            Self::KeyLimited { answer, .. } => f.write_str(&answer.limit_words()),
            Self::KeyTransport(_) => f.write_str("the connection failed while the key was fetched"),
            Self::KeyWebPage => f.write_str("the server sent a web page instead of the key"),
            Self::KeyLength { length, more } => {
                let more = if *more { "more than " } else { "" };
                write!(f, "the key has {more}{length} bytes instead of 16")
            }
            Self::Damaged { piece, length: 0 } => write!(f, "{piece} is damaged: it is empty"),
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
            Self::KeyTransport(error) | Self::KeyLimited { answer: error, .. } => {
                Some(error.as_ref())
            }
            Self::Io { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// The keys fetched so far, each once for all the pieces under it.
struct Keys {
    sender: Sender,
    /// By link, the one used last at the end.
    slots: Mutex<Vec<(Url, Arc<Slot>)>>,
    /// The servers that want to be left alone. A piece whose key comes from
    /// there is told so without another request.
    closed: Mutex<Vec<Closed>>,
}

/// The place of one key. It is locked while the key is on its way, so that
/// pieces which want the same key wait for the one request. `None` until an
/// answer is there: when the piece that asked is dropped half-way, the next
/// one in line finds it so and asks itself.
#[derive(Default)]
struct Slot(tokio::sync::Mutex<Option<Result<AesKey, Aes128Error>>>);

impl Keys {
    /// The key served at `link`.
    ///
    /// A failure goes to every piece that was waiting for this key, and is
    /// then forgotten: whoever comes later asks the server again.
    async fn get(&self, link: &Url) -> Result<AesKey, Aes128Error> {
        if !is_http(link) {
            return Err(Aes128Error::KeyLink);
        }
        let slot = self.slot(link);
        let mut answer = slot.0.lock().await;
        if let Some(answer) = &*answer {
            return answer.clone();
        }
        let fetched = self.fetch(link).await;
        if fetched.is_err() {
            self.slots().retain(|(_, known)| !Arc::ptr_eq(known, &slot));
        }
        *answer = Some(fetched.clone());
        fetched
    }

    /// The place for the key at `link`, a new one if there is none.
    fn slot(&self, link: &Url) -> Arc<Slot> {
        let mut slots = self.slots();
        let known = slots.iter().position(|(known, _)| known == link);
        let entry = match known {
            Some(index) => slots.remove(index),
            None => (link.clone(), Arc::default()),
        };
        let slot = Arc::clone(&entry.1);
        if slots.len() >= MOST_KEYS {
            slots.remove(0);
        }
        slots.push(entry);
        slot
    }

    fn slots(&self) -> MutexGuard<'_, Vec<(Url, Arc<Slot>)>> {
        // Nothing that runs under this lock leaves the list half changed.
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks the server for the key.
    async fn fetch(&self, link: &Url) -> Result<AesKey, Aes128Error> {
        let slot = self.sender.slot(link).await.map_err(refused)?;
        // With the slot in hand: the server may have turned another key away
        // while this one waited for it.
        if let Some((wait, answer)) = self.closed(link) {
            return Err(Aes128Error::KeyLimited {
                wait: Some(wait),
                answer: Arc::new(answer),
            });
        }
        // Built like the request for a segment: the same headers, and only
        // those for every host to another one.
        let request = self.sender.piece(link, None);
        match slot.offer(self.sender.send(request)).await {
            Ok(response) => read_key(response).await,
            Err(error) => {
                let wait = self.sender.long_wait(&error);
                let closed = wait.and_then(|wait| Closed::new(link, Refused::Key, &error, wait));
                if let Some(closed) = closed {
                    closed.join(&mut self.all_closed());
                }
                if wait.is_some() || is_busy(&error) {
                    return Err(Aes128Error::KeyLimited {
                        wait,
                        answer: Arc::new(server_only(&error)),
                    });
                }
                Err(refused(error))
            }
        }
    }

    /// What is left of the wait that the server of `link` has asked for.
    fn closed(&self, link: &Url) -> Option<(Duration, NetError)> {
        let mut closed = self.all_closed();
        closed.retain(|closed| !closed.is_over());
        let here = closed.iter().find(|closed| closed.is_of(link));
        here.map(Closed::rest)
    }

    fn all_closed(&self) -> MutexGuard<'_, Vec<Closed>> {
        self.closed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Aes128Error {
    /// True for a fault that asking for the key again can cure. The fetch
    /// does that, as often as it asks for a piece.
    pub(crate) fn may_pass(&self) -> bool {
        match self {
            Self::KeyTransport(error) => may_pass(error),
            Self::KeyStatus { status } => {
                StatusCode::from_u16(*status).is_ok_and(RetryPolicy::is_retryable_status)
            }
            _ => false,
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

/// Replaces the content of the file at `path` with the decrypted bytes.
///
/// The work runs on the blocking pool. When this future is dropped, the work
/// may still be going on there, and the folder may belong to another fetch a
/// moment later. See [`Files`] for why nothing in it is touched after that.
async fn rewrite(
    piece: PieceId,
    path: &Path,
    key: AesKey,
    iv: [u8; 16],
) -> Result<(), Aes128Error> {
    let work = Arc::new(Rewrite {
        piece,
        path: path.to_owned(),
        plain_path: plain_path(path),
        stopped: AtomicBool::new(false),
        files: Mutex::default(),
    });
    // Made before the work starts, and dropped with this future or at its
    // end, whichever comes first.
    let _stop = StopOnDrop(Arc::clone(&work));
    tokio::task::spawn_blocking(move || work.run(&key, iv))
        .await
        .unwrap_or_else(|error| {
            Err(Aes128Error::Io {
                piece,
                source: Arc::new(io::Error::other(error)),
            })
        })
}

/// Where the plain bytes of the piece at `path` are written. The name is the
/// same every time, so what a crash leaves is overwritten by the next try.
fn plain_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".plain");
    name.into()
}

/// One piece on its way from encrypted to plain.
struct Rewrite {
    piece: PieceId,
    path: PathBuf,
    plain_path: PathBuf,
    /// Set when the future is dropped: see [`Files`].
    stopped: AtomicBool,
    files: Mutex<Files>,
}

/// The two files of a [`Rewrite`].
///
/// Every single thing the work does in the folder (opening, reading,
/// writing, renaming) is a [`Rewrite::step`]: it takes this lock, looks at
/// `stopped`, and acts while it still has the lock. [`StopOnDrop`] sets
/// `stopped` and then takes the lock too. So one of the two comes first:
///
/// - A step has the lock. Then the drop waits until that step has ended,
///   which is one chunk read or written, the last bytes put on disk, or the
///   rename. No other step gets in between, because `stopped` is set
///   already. A rename is over before the drop returns, never after it.
/// - The drop has the lock. Then no step acts any more, and neither does
///   work that was still waiting for a free thread.
///
/// Between looking at `stopped` and acting on it there is no moment without
/// the lock, so there is no window for a late rename. The open files live
/// here too: the drop closes them, so that on Windows, where an open file
/// can keep its name occupied, the next fetch can create files of these
/// names at once.
#[derive(Default)]
struct Files {
    encrypted: Option<File>,
    plain: Option<File>,
    /// The second file is in the folder and has not taken the first one's
    /// place.
    plain_exists: bool,
}

/// Ends a [`Rewrite`] and removes the second file, if it is still there.
struct StopOnDrop(Arc<Rewrite>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        // Before the lock: a lock is not handed out in the order it was
        // asked for, and the work must not get ahead with another step.
        self.0.stopped.store(true, Ordering::SeqCst);
        let mut files = self.0.files();
        files.encrypted = None;
        files.plain = None;
        if files.plain_exists {
            let _ = fs::remove_file(&self.0.plain_path);
        }
    }
}

impl Rewrite {
    fn files(&self) -> MutexGuard<'_, Files> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Does one thing in the folder, unless the work was stopped.
    fn step<T>(&self, act: impl FnOnce(&mut Files) -> io::Result<T>) -> Result<T, Aes128Error> {
        let mut files = self.files();
        let done = if self.stopped.load(Ordering::SeqCst) {
            // Nobody waits for this answer any more.
            Err(io::Error::other("the decryption was stopped"))
        } else {
            act(&mut files)
        };
        done.map_err(|error| Aes128Error::Io {
            piece: self.piece,
            source: Arc::new(error),
        })
    }

    /// The whole work, on a thread that may block.
    fn run(&self, key: &AesKey, iv: [u8; 16]) -> Result<(), Aes128Error> {
        let length = self.step(|files| {
            let file = File::open(&self.path)?;
            let length = file.metadata()?.len();
            files.encrypted = Some(file);
            Ok(length)
        })?;
        let damaged = |length| Aes128Error::Damaged {
            piece: self.piece,
            length,
        };
        if length == 0 || length % BLOCK as u64 != 0 {
            return Err(damaged(length));
        }
        self.step(|files| {
            files.plain = Some(File::create(&self.plain_path)?);
            files.plain_exists = true;
            Ok(())
        })?;

        // Padding that is right is taken off either way. With `KeepInvalid`
        // a last block with wrong padding comes out whole, 16 bytes, which
        // right padding never leaves: that is how the two are told apart
        // below, in one pass over the piece.
        let mut decrypter = Decrypter::with_padding(key, iv, Padding::KeepInvalid);
        let mut encrypted = Vec::with_capacity(CHUNK);
        let mut plain = Vec::with_capacity(CHUNK);
        let mut head = Vec::with_capacity(HEAD_BYTES);
        loop {
            encrypted.clear();
            self.step(|files| {
                let file = files.encrypted.as_mut().ok_or_else(closed)?;
                file.take(CHUNK as u64).read_to_end(&mut encrypted)
            })?;
            if encrypted.is_empty() {
                break;
            }
            plain.clear();
            decrypter.update(&encrypted, &mut plain);
            keep_head(&mut head, &plain);
            self.step(|files| write(files, &plain))?;
        }

        plain.clear();
        // The length was checked above: this fails only for a file that was
        // changed in the meantime.
        decrypter.finish(&mut plain).map_err(|_| damaged(length))?;
        keep_head(&mut head, &plain);
        if plain.len() == BLOCK && !starts_like_media(&head) {
            return Err(Aes128Error::WrongKey { piece: self.piece });
        }
        self.step(|files| {
            write(files, &plain)?;
            // On disk before it takes the piece's place: the fetch gives the
            // piece its final name next, and that name promises that every
            // byte is there.
            files.plain.as_mut().ok_or_else(closed)?.sync_data()
        })?;
        self.step(|files| {
            files.encrypted = None;
            files.plain = None;
            fs::rename(&self.plain_path, &self.path)?;
            files.plain_exists = false;
            Ok(())
        })
    }
}

fn write(files: &mut Files, plain: &[u8]) -> io::Result<()> {
    files.plain.as_mut().ok_or_else(closed)?.write_all(plain)
}

fn closed() -> io::Error {
    io::Error::other("the file is closed")
}

/// How much of a piece's start is looked at: the longest AAC frame, and the
/// header of the one after it.
const HEAD_BYTES: usize = 8191 + ADTS_HEADER;
const ADTS_HEADER: usize = 7;
/// The length of a transport stream packet, and the byte each starts with.
const TS_PACKET: usize = 188;
const TS_SYNC: u8 = 0x47;

/// Adds to `head` what it still lacks of the plain text's first bytes.
fn keep_head(head: &mut Vec<u8>, plain: &[u8]) {
    let room = HEAD_BYTES - head.len();
    head.extend_from_slice(&plain[..plain.len().min(room)]);
}

/// True if a piece that starts with `head` is surely media. This decides
/// whether a key was right when the padding speaks against it, so each kind
/// must show at least three bytes that noise has only by a rare accident,
/// or two that stand in two places.
fn starts_like_media(head: &[u8]) -> bool {
    let transport_stream = head.first() == Some(&TS_SYNC) && head.get(TS_PACKET) == Some(&TS_SYNC);
    let mp4 = head.get(4..8).is_some_and(|kind| {
        [b"ftyp", b"styp", b"moof", b"sidx", b"moov"]
            .iter()
            .any(|known| kind == known.as_slice())
    });
    // An AAC frame says how long it is, and the next one starts right there.
    let aac = adts_frame(head)
        .and_then(|length| head.get(length..))
        .is_some_and(|next| adts_frame(next).is_some());
    transport_stream || mp4 || aac || head.starts_with(b"ID3")
}

/// The length of the AAC frame `data` starts with, from its ADTS header.
fn adts_frame(data: &[u8]) -> Option<usize> {
    let header = data.first_chunk::<ADTS_HEADER>()?;
    // Twelve bits set, then the MPEG version (either), then two zero bits.
    if header[0] != 0xFF || header[1] & 0xF6 != 0xF0 {
        return None;
    }
    let length = usize::from(header[3] & 0x03) << 11
        | usize::from(header[4]) << 3
        | usize::from(header[5]) >> 5;
    (length >= ADTS_HEADER).then_some(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AAC frames of these lengths, one after the other.
    fn aac(lengths: &[usize]) -> Vec<u8> {
        let mut data = Vec::new();
        for length in lengths {
            let mut frame = vec![0xAB; *length];
            frame[..ADTS_HEADER].copy_from_slice(&[
                0xFF,
                0xF1,
                0x50,
                0x80 | (length >> 11) as u8,
                (length >> 3) as u8,
                (length << 5) as u8 | 0x1F,
                0xFC,
            ]);
            data.extend_from_slice(&frame);
        }
        data
    }

    #[test]
    fn a_damaged_piece_says_how() {
        let damaged = |length| {
            let piece = PieceId::Segment(3);
            Aes128Error::Damaged { piece, length }.to_string()
        };
        assert_eq!(damaged(0), "segment 3 is damaged: it is empty");
        assert_eq!(
            damaged(501),
            "segment 3 is damaged: its 501 bytes are not a multiple of 16"
        );
    }

    #[test]
    fn the_start_of_media_is_told_from_noise() {
        let mut packets = vec![0xAA; 4 * TS_PACKET];
        for packet in packets.chunks_mut(TS_PACKET) {
            packet[0] = TS_SYNC;
        }
        assert!(starts_like_media(&packets));
        // One sync byte alone could be anything.
        assert!(!starts_like_media(&packets[..TS_PACKET]));
        packets[TS_PACKET] = 0;
        assert!(!starts_like_media(&packets));

        for kind in [b"ftyp", b"styp", b"moof", b"sidx", b"moov"] {
            let mut data = vec![0, 0, 0, 24];
            data.extend_from_slice(kind);
            assert!(starts_like_media(&data), "{kind:?}");
        }
        assert!(!starts_like_media(b"\0\0\0\x18mdat"));
        assert!(starts_like_media(b"ID3\x04\0\0\0\0\0\x3f"));
        assert!(!starts_like_media(b"WEBVTT\n\n00:00.000 --> 00:01.000\n"));
        assert!(!starts_like_media(b""));
    }

    #[test]
    fn aac_is_known_by_two_frames_in_a_row() {
        assert!(starts_like_media(&aac(&[371, 402])));
        // The longest frame there is still leaves the next one in sight.
        let mut head = Vec::new();
        keep_head(&mut head, &aac(&[8191, 300]));
        assert_eq!(head.len(), HEAD_BYTES);
        assert!(starts_like_media(&head));

        assert!(!starts_like_media(&aac(&[371])));
        let mut broken = aac(&[371, 402]);
        broken[371] = 0;
        assert!(!starts_like_media(&broken));
        // A frame shorter than its own header.
        assert!(!starts_like_media(&[0xFF, 0xF1, 0x50, 0x80, 0, 0x1F, 0xFC]));
    }

    #[test]
    fn the_start_is_gathered_from_small_parts() {
        let data = aac(&[5000, 5000]);
        let mut head = Vec::new();
        for part in data.chunks(1000) {
            keep_head(&mut head, part);
        }
        assert_eq!(head, data[..HEAD_BYTES]);
    }

    #[test]
    fn the_drop_waits_for_the_step_that_runs_and_lets_no_other_start() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-stream-tests")
            .join(format!("aes-step-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("a folder");
        let path = folder.join("seg.ts.part");
        let work = Arc::new(Rewrite {
            piece: PieceId::Segment(0),
            plain_path: plain_path(&path),
            path,
            stopped: AtomicBool::new(false),
            files: Mutex::default(),
        });
        fs::write(&work.path, b"encrypted").expect("written");
        fs::write(&work.plain_path, b"plain").expect("written");
        work.files().plain_exists = true;

        let stop = StopOnDrop(Arc::clone(&work));
        let (started, running) = std::sync::mpsc::channel();
        let thread = std::thread::spawn({
            let work = Arc::clone(&work);
            move || {
                // A rename that takes its time, with the drop in the middle.
                let renamed = work.step(|files| {
                    started.send(()).expect("the test waits");
                    while !work.stopped.load(Ordering::SeqCst) {
                        std::thread::yield_now();
                    }
                    // Time for a drop that does not wait to come back.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    fs::rename(&work.plain_path, &work.path)?;
                    files.plain_exists = false;
                    Ok(())
                });
                renamed.expect("a step that runs is not cut off");
                work.step(|_| -> io::Result<()> { panic!("a step after the drop") })
            }
        });
        running.recv().expect("the step runs");
        drop(stop);
        // No wait here: the rename is over by the time the drop returns.
        assert_eq!(fs::read(&work.path).expect("the piece"), b"plain");
        assert!(!work.plain_path.exists());
        let after = thread.join().expect("the second step never ran");
        assert!(matches!(after, Err(Aes128Error::Io { .. })));
        fs::remove_dir_all(&folder).expect("cleaned up");
    }

    #[test]
    fn no_more_than_64_keys_are_held_and_the_last_used_stay() {
        let link = |n: usize| Url::parse(&format!("https://keys.example/{n}")).expect("a url");
        let net = Net::new(&allmedia_net::NetConfig::default()).expect("a client");
        let aes = Aes128::new(net, &StreamRequest::new(link(0))).expect("a decryptor");
        let first = aes.keys.slot(&link(0));
        for n in 1..200 {
            aes.keys.slot(&link(n));
            // Used all the time, so it is never the oldest.
            assert!(Arc::ptr_eq(&first, &aes.keys.slot(&link(0))));
            assert!(aes.keys.slots().len() <= MOST_KEYS);
        }
        assert_eq!(aes.keys.slots().len(), MOST_KEYS);
        let held: Vec<Url> = aes
            .keys
            .slots()
            .iter()
            .map(|(url, _)| url.clone())
            .collect();
        assert!(held.contains(&link(199)) && !held.contains(&link(1)));
    }

    #[test]
    fn every_fault_has_its_own_sentence() {
        let piece = PieceId::Segment(3);
        let io = Arc::new(io::Error::other("no space left"));
        for (error, text) in [
            (Aes128Error::KeyLink, "the key's link is not http or https"),
            (
                Aes128Error::KeyRefused { status: 403 },
                "the server refused the key (status 403)",
            ),
            (
                Aes128Error::KeyStatus { status: 404 },
                "the server answered 404 instead of the key",
            ),
            (
                Aes128Error::KeyWebPage,
                "the server sent a web page instead of the key",
            ),
            (
                Aes128Error::KeyLength {
                    length: 15,
                    more: false,
                },
                "the key has 15 bytes instead of 16",
            ),
            (
                Aes128Error::KeyLength {
                    length: 1024,
                    more: true,
                },
                "the key has more than 1024 bytes instead of 16",
            ),
            (
                Aes128Error::Damaged {
                    piece,
                    length: 1001,
                },
                "segment 3 is damaged: its 1001 bytes are not a multiple of 16",
            ),
            (
                Aes128Error::WrongKey { piece },
                "the key does not fit segment 3",
            ),
            (
                Aes128Error::Io { piece, source: io },
                "the file of segment 3 could not be rewritten: no space left",
            ),
        ] {
            assert_eq!(error.to_string(), text);
        }
    }
}
