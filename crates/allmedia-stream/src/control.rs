//! What a caller holds while a fetch runs: progress, cancellation, a speed
//! limit, and the place where decryption plugs in.

use std::{error::Error, fmt, future::Future, path::Path, pin::Pin, sync::Arc};

use tokio::sync::watch;
use url::Url;

use crate::PieceId;

/// A boxed future, so [`Throttle`] and [`Decryptor`] work as trait objects
/// without a helper crate.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How far a fetch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// Pieces complete on disk, counting those an earlier fetch left.
    pub pieces_done: usize,
    /// Pieces the stream has: its segments, and its initialization section
    /// if it has one.
    pub pieces_total: usize,
    /// Bytes of the complete pieces, plus what has arrived of the pieces on
    /// their way. A piece that fails and is asked for again gives its bytes
    /// back first, so this can step down.
    pub bytes: u64,
    /// Of `bytes`, those the next fetch finds in the folder if this one is
    /// cut off now. While pieces arrive that is the complete ones and what was
    /// synced of others, see
    /// [`FetchOptions::sync_every`](crate::FetchOptions::sync_every); the last
    /// report of a fetch that was stopped has everything it kept.
    pub kept: u64,
    /// The size of the whole stream, once there is something to go by: see
    /// [`Sizes`](crate::Sizes). It can be corrected in both directions while
    /// it is an estimate, and is never less than `bytes`.
    pub total: Option<u64>,
    /// `total` is an estimate: the size of some piece is not known.
    pub estimated: bool,
    /// Pieces that are being asked for or arriving.
    pub active: usize,
}

/// A function that is told how far a fetch is.
///
/// It is called from the task that runs the fetch, one call at a time and in
/// order: once at the start (with what an earlier fetch left), after every
/// piece, and about ten times a second while bytes arrive. Keep it short;
/// send to a channel from it if the work is long.
#[derive(Clone)]
pub struct ProgressFn(Arc<dyn Fn(Progress) + Send + Sync>);

impl ProgressFn {
    /// Wraps a function or closure.
    pub fn new(function: impl Fn(Progress) + Send + Sync + 'static) -> Self {
        Self(Arc::new(function))
    }

    pub(crate) fn call(&self, progress: Progress) {
        (self.0)(progress);
    }
}

impl fmt::Debug for ProgressFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressFn")
    }
}

/// Stops a fetch from outside. Cheap to clone; clones stop the same fetch.
///
/// A cancelled fetch ends with [`StreamError::Cancelled`] within moments,
/// also in the middle of a piece. Every complete piece stays in the folder
/// and in the state file, so the next fetch into that folder carries on. So
/// does the beginning of a piece, if the server can send the rest of it alone.
/// If no segment is complete, there is less than 64 KiB of such beginnings and
/// the fetch did not go on from an earlier one, it removes what it made, and
/// the folder is free for another one. With two exceptions it is then as it was
/// before:
///
/// - Of several fetches that start on a missing folder at the same moment and
///   are all cancelled, the empty folder may stay.
/// - The complete pieces of another stream in the folder are given up when the
///   fetch takes it. Their files stay, but the state file that listed them is
///   gone, so a later fetch of that stream downloads them again.
///
/// Dropping the future of a fetch stops it too, but nobody waits for it then:
/// a thread that is taking or giving back the folder may still be at it.
///
/// [`StreamError::Cancelled`]: crate::StreamError::Cancelled
#[derive(Debug, Clone)]
pub struct Cancel {
    flag: Arc<watch::Sender<bool>>,
}

impl Cancel {
    /// A handle that has not been used yet.
    pub fn new() -> Self {
        Self {
            flag: Arc::new(watch::channel(false).0),
        }
    }

    /// Stops every fetch that holds a clone of this handle, and every fetch
    /// started with it later.
    pub fn cancel(&self) {
        self.flag.send_replace(true);
    }

    /// True once [`Cancel::cancel`] was called.
    pub fn is_cancelled(&self) -> bool {
        *self.flag.borrow()
    }

    /// Waits until [`Cancel::cancel`] is called. Returns at once if it
    /// already was.
    pub async fn cancelled(&self) {
        let mut flag = self.flag.subscribe();
        // The sender lives in `self`, so the wait can only end with `true`.
        let _ = flag.wait_for(|cancelled| *cancelled).await;
    }
}

impl Default for Cancel {
    fn default() -> Self {
        Self::new()
    }
}

/// A speed limit the fetch reports to.
///
/// The fetch calls [`Throttle::consume`] for everything it receives, the
/// playlist and the index of a DASH file included: at most 16 KiB of a piece
/// at a time, before they are counted or written. It waits for the call to
/// return. An implementation that shares one budget with other downloads
/// sleeps in it for as long as the budget asks.
///
/// So at any moment no more is counted than the budget has let through. A
/// fetch that is stopped keeps the 16 KiB each connection is waiting for at
/// that moment, and that is all it can have beyond the budget.
pub trait Throttle: Send + Sync + fmt::Debug {
    /// Accounts for `bytes` just received and returns when the download may
    /// go on.
    ///
    /// The bytes count from the first poll on, also when the future is
    /// dropped before it is ready: a fetch that is stopped keeps what it has.
    /// With no bytes it returns when everything that was accounted for has
    /// been waited out. The fetch asks that before each request.
    fn consume(&self, bytes: u64) -> BoxFuture<'_, ()>;
}

/// Knows whether the disk has room for a stream.
///
/// The fetch asks before it asks the server for the first piece, and again
/// whenever its estimate of the size has grown.
pub trait Room: Send + Sync + fmt::Debug {
    /// Whether a stream of `total` bytes fits, of which `there` are on the
    /// disk already. The two are the same while nothing tells the size.
    ///
    /// # Errors
    ///
    /// What is needed and what there is. The fetch ends with
    /// [`StreamError::NoRoom`](crate::StreamError::NoRoom).
    fn check(&self, total: u64, there: u64) -> BoxFuture<'_, Result<(), NoRoom>>;
}

/// The disk has no room for a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoRoom {
    /// Bytes the rest of the download needs.
    pub needed: u64,
    /// Bytes that are free.
    pub free: u64,
}

/// One encrypted piece, handed to a [`Decryptor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedPiece<'a> {
    /// Which piece of the stream this is.
    pub piece: PieceId,
    /// Where the piece's bytes are: complete, still encrypted, under the
    /// temporary name. The decryptor replaces the content of this file.
    pub path: &'a Path,
    /// Where the 16 key bytes are served, resolved against the playlist.
    pub key_uri: &'a Url,
    /// The initialization vector: the key tag's own, or for a segment whose
    /// key tag has none, the segment's media sequence number.
    pub iv: [u8; 16],
    /// The segment's media sequence number. `None` for the initialization
    /// section, which has no number.
    pub sequence: Option<u64>,
}

/// Decrypts the pieces of a stream under ordinary HLS encryption
/// (`METHOD=AES-128`, the key served openly from the link in the playlist).
///
/// This is the one place where decryption plugs into a fetch. It is called
/// once for every encrypted piece, after the piece is complete on disk under
/// its temporary name and before it gets its final name, so a piece under
/// its final name is always decrypted. A piece an earlier fetch completed is
/// not handed over again.
///
/// A fetch without a decryptor refuses an encrypted stream before it
/// downloads anything. DRM is never handed to a decryptor: a stream under
/// DRM ends in [`StreamError::Drm`].
///
/// [`StreamError::Drm`]: crate::StreamError::Drm
pub trait Decryptor: Send + Sync + fmt::Debug {
    /// Gets what [`decrypt`](Self::decrypt) needs beside the piece: its key.
    /// Called right before that, and the file at `piece.path` is not to be
    /// touched yet.
    ///
    /// The piece is still what the server sent then. If this fails, or the
    /// fetch is stopped while it waits, the piece stays in the folder, and is
    /// not downloaded again for want of a key.
    ///
    /// Other pieces are downloaded while this waits, so it can be asked for
    /// some of them before it has an answer for the first. What it asks of a
    /// server comes on top of the requests of the fetch.
    ///
    /// The default gets nothing, and leaves it all to `decrypt`.
    ///
    /// # Errors
    ///
    /// As those of [`decrypt`](Self::decrypt).
    fn prepare<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn Error + Send + Sync>>> {
        let _ = piece;
        Box::pin(async { Ok(()) })
    }

    /// Replaces the content of `piece.path` with the decrypted bytes.
    ///
    /// The future is dropped when the fetch is stopped. Work it has handed
    /// to another thread by then must not touch the file afterwards: the
    /// folder may already belong to the next fetch.
    ///
    /// # Errors
    ///
    /// Any error fails the fetch, naming the piece. One that
    /// [`Aes128`](crate::aes::Aes128) calls a passing fault of the key's
    /// server is first tried again like that of a piece.
    fn decrypt<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn Error + Send + Sync>>>;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn cancel_wakes_a_waiter_and_stays_set() {
        let cancel = Cancel::new();
        assert!(!cancel.is_cancelled());

        let waiter = tokio::spawn({
            let cancel = cancel.clone();
            async move { cancel.cancelled().await }
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!waiter.is_finished());

        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(60), waiter)
            .await
            .expect("the waiter wakes")
            .expect("the waiter does not panic");
        assert!(cancel.is_cancelled());

        // Asking again returns at once.
        tokio::time::timeout(Duration::from_secs(60), cancel.cancelled())
            .await
            .expect("already cancelled");
    }

    #[test]
    fn the_progress_function_is_called_with_what_it_is_given() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let function = ProgressFn::new({
            let seen = Arc::clone(&seen);
            move |progress| seen.lock().expect("lock").push(progress)
        });
        let progress = Progress {
            pieces_done: 3,
            pieces_total: 40,
            bytes: 1200,
            ..Progress::default()
        };
        function.call(progress);
        assert_eq!(*seen.lock().expect("lock"), [progress]);
        assert_eq!(format!("{function:?}"), "ProgressFn");
    }
}
