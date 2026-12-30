//! Speed limits that somebody else keeps.

use std::fmt;
use std::pin::Pin;

/// What [`Throttle::take`] gives.
pub type Taken<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// A speed limit. The session does not keep limits itself; it tells one of
/// these about every byte that comes from peers, or goes to them, and waits
/// until it says that there is room for more. Web seeds count as peers here.
///
/// One throttle can be shared by several torrents, and by other downloads.
///
/// ```
/// use std::time::Duration;
///
/// use allmedia_torrent::session::{Taken, Throttle};
///
/// /// So many bytes per second on each connection.
/// #[derive(Debug)]
/// struct Steady(u64);
///
/// impl Throttle for Steady {
///     fn take(&self, bytes: u64) -> Taken<'_> {
///         let time = Duration::from_micros(bytes * 1_000_000 / self.0);
///         Box::pin(tokio::time::sleep(time))
///     }
/// }
/// ```
pub trait Throttle: fmt::Debug + Send + Sync {
    /// Accounts for so many bytes and comes back once they fit under the
    /// limit.
    ///
    /// Bytes from peers have arrived already when this is called, and the
    /// next ones are read only after it has come back. Bytes to peers are
    /// sent after it has come back. If the torrent is paused meanwhile the
    /// future is dropped; the bytes may count all the same.
    fn take(&self, bytes: u64) -> Taken<'_>;
}
