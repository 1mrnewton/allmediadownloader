//! A multi-connection HTTP download engine (an "accelerator").
//!
//! - **Dynamic segmentation**: a file is split across several connections, and
//!   a connection that finishes early takes over half of the slowest
//!   remaining range, so every connection stays busy to the end.
//! - **Resume** across restarts: [`ResumeState`] is plain serde data you can
//!   store anywhere. If the file changed on the server, or the partial file
//!   is gone or cut short, the download starts over instead of producing a
//!   corrupt file.
//! - **Nothing is claimed that the disk could still lose**: the partial file
//!   is synced now and then ([`DownloadOptions::sync_every`]), and a resume
//!   goes on from the last time. A disk that is pulled out, a full one or a
//!   power cut costs a few seconds of the download, and never leaves holes in
//!   it. A slow one costs nothing. A partial file that is deleted under the
//!   download is noticed as often, and ends it.
//! - **Two ways to stop**: [`pause`](DownloadHandle::pause) saves what there
//!   is, and [`cancel`](DownloadHandle::cancel), for a download that is
//!   removed, waits for no disk.
//! - **Link refresh**: downloads come from a [`Source`]. When a signed link
//!   expires mid-download (401/403/410), the source is asked for a new one and
//!   the same file continues.
//! - **Connection caps**: when the server refuses a connection (429, 503, or
//!   403 while others get data from the same link), the download goes on
//!   with fewer, until there is a fresh link.
//! - **Left alone when it asks for it**: a server that names a wait in
//!   `Retry-After` is not asked before that. If it is too long to sit out
//!   ([`Net::sits_out`](allmedia_net::Net::sits_out)), the connections that get
//!   data finish, and without one the download ends with
//!   [`EngineError::RateLimited`] and what it has.
//! - **One file, start to end**: every range response is checked against
//!   the size, ETag and date of the first one (and asked for with
//!   `If-Range` when the probe returned a strong ETag). A file replaced in
//!   mid-download, or a fresh link to another file, ends with
//!   [`EngineError::FileChanged`]. A server that sends no ETag for the
//!   same file, another one with every reply, or the whole file to every
//!   `If-Range`, is not mistaken for one.
//! - **Files stay whole**: a finished download never replaces what is at its
//!   place by then, but takes the next free name
//!   ([`DownloadOptions::replace`]). [`reserve`] keeps two downloads,
//!   also of two processes, from choosing one partial file, and a lock keeps
//!   them from writing into it ([`EngineError::PartialInUse`]).
//! - **Room on the disk** is checked as soon as the size is known, before
//!   anything is written ([`EngineError::DiskFull`]). A resumed download
//!   needs room only for what is missing. [`free_space`] tells how much
//!   there is.
//! - **Retries** count failures in a row: a connection that keeps breaking
//!   but keeps delivering is retried until the file is complete.
//! - **Headers stay home**: what was given for a link (cookies, a token, a
//!   referer) is not sent to another origin it redirects to. A user name and
//!   password inside a link go with every request for the file, under the
//!   same rule.
//! - **A connection for each range**, also where the server has HTTP/2, over
//!   which they would share one.
//! - **Bytes as they are sent**: a file that a server sends packed although it
//!   was asked not to is saved packed, under a name that says so
//!   ([`ProbeInfo::packed`]).
//! - **Downloads share a host's connections**: the connections one host
//!   allows are divided evenly between the downloads on it. A download that
//!   starts gets one at once and its even part soon after, and when one ends
//!   the others grow back.
//! - **Speed limits**: a [`RateLimiter`] per download and one engine-wide,
//!   both adjustable live. The engine-wide one is divided evenly between the
//!   running downloads (each holds a [`RateShare`]), not between connections.
//! - Falls back to one connection when the server doesn't support ranges.
//!
//! ```no_run
//! use std::sync::Arc;
//! use allmedia_engine::{DownloadRequest, Engine, Outcome, UrlSource};
//! use allmedia_net::{Net, NetConfig, Url};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let engine = Engine::new(Net::new(&NetConfig::default())?);
//! let source = Arc::new(UrlSource::new(Url::parse("https://example.com/big.iso")?));
//! let handle = engine.start(DownloadRequest::new(source, "big.iso"));
//! match handle.wait().await? {
//!     Outcome::Completed { bytes, .. } => println!("done, {bytes} bytes"),
//!     Outcome::Paused(state) => println!("paused, resumable: {}", state.is_some()),
//! }
//! # Ok(()) }
//! ```
//!
//! The engine has no global state and no AMD-specific types; it only needs
//! a tokio runtime and an [`allmedia_net::Net`].

mod download;
mod error;
mod file;
mod limits;
mod marks;
mod packed;
mod probe;
mod progress;
mod rate;
mod room;
mod same;
mod segments;
#[cfg(feature = "slow-disk")]
#[doc(hidden)]
pub mod slow_disk;
mod source;
mod synced;
mod traffic;
mod watch;

pub use download::{
    DownloadControl, DownloadHandle, DownloadOptions, DownloadRequest, Engine, FileCheck, Outcome,
    ResumeState,
};
pub use error::{EngineError, ReserveError};
pub use file::{Reservation, numbered, reserve, without_number};
pub use marks::Marks;
pub use packed::Packing;
pub use probe::{MAX_FILENAME_BYTES, ProbeInfo, sanitize_filename};
pub use progress::{Progress, SpeedMeter};
pub use rate::{RateLimiter, RateShare};
pub use room::{allocated, free_space};
pub use same::SameFile;
pub use segments::{RangeProgress, Segment, SegmentIdx, SegmentTable};
pub use source::{BoxFuture, Source, SourceRequest, UrlSource};
