//! Torrents as a kind of download.
//!
//! A job that is a torrent has [`record::TorrentMeta`] in its record. Its run is not
//! a [`crate::task::JobTask`] but a [`run::TorrentTask`], which talks to the
//! one session of the app ([`hub::Hub`]). The rest of the job is like any
//! other: its place in the queue, its state, its row in the database.
//!
//! - `actor`: what the core's actor does with these jobs. It is a part of the
//!   actor, and here to be with the rest
//! - `asked`: what a request says about a torrent, read before the actor hears
//!   of it
//! - `run`: the life of a torrent in the session, in a task of its own
//! - `hub`: the session, started with the first torrent, and its limits
//! - `limits`: what one torrent may take and give, beside what counts for all
//! - `kept`: what is saved beside the database: the torrent files, how far
//!   each torrent is, the nodes of the DHT
//! - `place`: where the files go, and their removal
//! - `record`: what is saved with the job
//! - `facts`: what a window is told
//! - `failures`: why a torrent can't be downloaded

pub(crate) mod asked;
pub(crate) mod facts;
pub(crate) mod failures;
pub(crate) mod hub;
pub(crate) mod kept;
pub(crate) mod limits;
pub(crate) mod place;
pub(crate) mod record;
pub(crate) mod run;
#[cfg(test)]
pub(crate) mod test_dir;

use std::{
    fmt,
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use allmedia_store::JobId;
use allmedia_torrent::dht::WELL_KNOWN_BOOTSTRAP;
use tokio::sync::oneshot;

use crate::CoreError;

pub use facts::{
    FilePriority, SeedingEnd, TorrentCondition, TorrentDetails, TorrentEntry, TorrentFacts,
    TorrentFileState, TorrentInfo, TorrentPeer, TorrentStage, TorrentTracker, TorrentTrouble,
};
pub use limits::{LimitsInForce, TorrentLimits};
pub use record::SeedLimit;

/// How torrents reach others, beside what the user can set
/// ([`crate::settings::Values::torrent_port`] and those after it).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TorrentConfig {
    /// The address at which peers can connect. The default is every IPv4
    /// address of the machine.
    pub ip: IpAddr,
    /// The port for them, instead of the one in the settings. With 0 any that
    /// is free. What is given here is not written into the settings.
    pub port: Option<u16>,
    /// Whether peers are looked for in the distributed hash table (DHT),
    /// instead of [`crate::settings::Values::find_peers`].
    pub dht: Option<bool>,
    /// The nodes from which the DHT is joined, as `host:port`. They are asked
    /// only while too few others are known: the first time, as a rule. The
    /// default is [`WELL_KNOWN_BOOTSTRAP`].
    pub bootstrap: Vec<String>,
    /// How long a magnet link may take to get its details from peers, before
    /// the job fails ([`crate::TorrentProblem::NoDetails`]). It counts
    /// from the last time that something of them has arrived.
    pub details_patience: Duration,
    /// How long a torrent has nobody to talk to before its facts say so
    /// ([`TorrentTrouble::NoPeers`]).
    pub no_peers_after: Duration,
    /// Whether a torrent goes on sending once it is complete, for as long as
    /// the user's limits say. The default. Without this it ends with its last
    /// piece ([`SeedingEnd::Stopped`]); while it downloads it gives to others
    /// all the same, or nobody would give it anything.
    pub seeds: bool,
    /// The folder for what is saved about torrents beside the database.
    /// `None`: `torrents`, next to the database. What it holds of jobs that
    /// are not in this database is deleted, so several cores with their
    /// databases in one folder need one for each. A core without a database
    /// keeps nothing there.
    pub folder: Option<PathBuf>,
}

impl Default for TorrentConfig {
    fn default() -> Self {
        Self {
            ip: Ipv4Addr::UNSPECIFIED.into(),
            port: None,
            dht: None,
            bootstrap: WELL_KNOWN_BOOTSTRAP.map(str::to_owned).to_vec(),
            details_patience: Duration::from_secs(10 * 60),
            no_peers_after: Duration::from_secs(30),
            seeds: true,
            folder: None,
        }
    }
}

/// A `.torrent` file that somebody has already ([`crate::AddRequest::torrent`]).
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TorrentFile {
    /// What is in it.
    Bytes(Arc<[u8]>),
    /// Where it is. It is read once, when the job is added, and has to be a
    /// regular file.
    Path(PathBuf),
}

impl fmt::Debug for TorrentFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(bytes) => write!(f, "Bytes({} bytes)", bytes.len()),
            Self::Path(path) => f.debug_tuple("Path").field(path).finish(),
        }
    }
}

/// What a UI asks of a torrent alone.
pub(crate) enum TorrentCommand {
    Details(JobId, oneshot::Sender<Result<TorrentDetails, CoreError>>),
    SetFiles(
        JobId,
        Vec<(usize, FilePriority)>,
        oneshot::Sender<Result<(), CoreError>>,
    ),
    SetSequential(JobId, bool, oneshot::Sender<Result<(), CoreError>>),
    SetLimits(JobId, TorrentLimits, oneshot::Sender<Result<(), CoreError>>),
    StopSeeding(JobId, oneshot::Sender<Result<(), CoreError>>),
}

/// The largest torrent file that is read. Those of a hundred thousand files,
/// or of a terabyte in small pieces, have less than half of it.
pub(crate) const MOST_BYTES: usize = 32 << 20;

/// Whether a file with this name, or of this `Content-Type`, is a torrent.
pub(crate) fn is_torrent_file(name: &str, content_type: Option<&str>) -> bool {
    let essence = content_type.and_then(|kind| kind.split(';').next());
    let by_type = essence.is_some_and(|essence| {
        essence
            .trim()
            .eq_ignore_ascii_case("application/x-bittorrent")
    });
    let end = name.len().checked_sub(".torrent".len());
    by_type
        || end
            .and_then(|end| name.get(end..))
            .is_some_and(|end| end.eq_ignore_ascii_case(".torrent"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_torrent_file_is_known_by_its_name_or_its_type() {
        for (name, kind) in [
            ("a.torrent", None),
            ("Ä.TORRENT", Some("application/octet-stream")),
            ("get.php", Some("application/x-bittorrent")),
            ("get", Some("Application/X-BitTorrent ; charset=x")),
        ] {
            assert!(is_torrent_file(name, kind), "{name}");
        }
        for (name, kind) in [
            ("a.torrent.zip", Some("application/zip")),
            ("torrent", None),
            ("äöüäöü", Some("application/x-bittorrent-x")),
            ("", Some("")),
        ] {
            assert!(!is_torrent_file(name, kind), "{name}");
        }
    }
}
