//! What a window is told about a torrent.

use std::{net::SocketAddr, time::Duration};

use allmedia_torrent::{
    Info, Metainfo,
    peer::Bitfield,
    session::{
        self, DetailsSearch, PeerFinder, PeerInfo, PeerSource, TorrentState, TorrentStats,
        TrackerInfo, TrackerState,
    },
    storage::Layout,
    tracker::TrackerName,
};
use serde::{Deserialize, Serialize};

use super::{
    limits::{LimitsInForce, TorrentLimits},
    record::{Marks, Seeding, TorrentMeta},
};
use crate::{JobRange, ranges::close_gaps};

/// What is in a torrent, before anything of it is downloaded
/// ([`crate::Inspection::Torrent`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TorrentInfo {
    /// The name of its file, or of the folder with its files.
    pub name: String,
    /// The hash that names the torrent, in hexadecimal digits.
    pub info_hash: String,
    pub files: Vec<TorrentEntry>,
    /// The bytes of all files.
    pub size: u64,
    /// Its trackers by scheme and host. The rest of a link can hold a key.
    pub trackers: Vec<String>,
    /// Its peers may only be found by its trackers.
    pub is_private: bool,
}

/// A file of a torrent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TorrentEntry {
    /// Its number, which [`crate::Choice::Torrent`] and
    /// [`crate::CoreHandle::set_files`] go by. Not always its place in the
    /// list: what only fills a piece up has a number, and is no file.
    pub index: usize,
    /// The folders it is in and then its name, as the torrent spells them.
    /// The torrent's own name is not in front.
    pub path: Vec<String>,
    pub length: u64,
}

impl TorrentInfo {
    pub(crate) fn of(metainfo: &Metainfo) -> Self {
        let info = metainfo.info();
        let files = entries(info).collect::<Vec<_>>();
        let mut trackers: Vec<String> = Vec::new();
        for link in metainfo.tracker_tiers().into_iter().flatten() {
            let name = TrackerName::of(link).to_string();
            if !trackers.contains(&name) {
                trackers.push(name);
            }
        }
        Self {
            name: info.name().to_owned(),
            info_hash: info.info_hash().to_string(),
            size: files.iter().map(|file| file.length).sum(),
            files,
            trackers,
            is_private: info.is_private(),
        }
    }
}

fn entries(info: &Info) -> impl Iterator<Item = TorrentEntry> {
    let files = info.files().iter().enumerate();
    let files = files.filter(|(_, file)| !file.is_padding());
    files.map(|(index, file)| TorrentEntry {
        index,
        path: match file.path() {
            // The file of a torrent that has only one.
            [] => vec![info.name().to_owned()],
            path => path.to_vec(),
        },
        length: file.length(),
    })
}

/// How much a file of a torrent is wanted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FilePriority {
    /// It is not downloaded. What there is of it already stays.
    Skip,
    /// After all others.
    Low,
    #[default]
    Normal,
    /// Before all others.
    High,
}

/// What a torrent is doing. The [`crate::JobState`] of its job says the rest:
/// whether it waits in the queue, is paused, has failed or is complete.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TorrentStage {
    /// Nothing: it has no connections.
    #[default]
    Idle,
    /// It came as a magnet link, and asks peers what is in it.
    GettingDetails {
        /// How much of the answer has arrived, from 0 to 99.
        percent: u8,
    },
    /// The files on disk are compared with the torrent.
    Checking {
        percent: u8,
        /// Pieces that have been looked at, of `pieces`.
        checked: u32,
        /// Pieces of the whole torrent.
        pieces: u32,
    },
    Downloading,
    /// It is complete and sends to others. Its job is
    /// [`crate::JobState::Completed`] and takes no place in the queue.
    Seeding,
}

/// Why a torrent that is complete has stopped sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SeedingEnd {
    /// It has sent as much as [`crate::settings::Values::seed_ratio`] says, or
    /// its own limit ([`TorrentLimits::seeding`]).
    Ratio,
    /// It has sent for as long as [`crate::settings::Values::seed_time`] says,
    /// or its own limit.
    Time,
    /// The user has ended it.
    Stopped,
    /// Its files are not where they were: moved, deleted, or on a disk that
    /// is not connected.
    FilesGone,
    /// It went wrong. The log says how.
    #[serde(other)]
    Failed,
}

/// What stands in the way of a torrent that goes on all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TorrentTrouble {
    /// Nobody is there to download from. It goes on looking.
    NoPeers,
    /// All of its trackers say that they do not serve it, and nobody else has
    /// been found so far.
    TrackersRefused,
}

/// What a row of the list shows of a torrent
/// ([`crate::JobDetails::torrent`]). How far the download is, its speed and
/// its peers are in [`crate::JobProgress`] as for every other job.
///
/// It is brought up to date about once a second while the torrent runs, and
/// told with [`crate::CoreEvent::Changed`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TorrentFacts {
    /// The hash that names the torrent, in hexadecimal digits.
    pub info_hash: String,
    pub stage: TorrentStage,
    /// How many of its files are downloaded, of how many. `None` until it is
    /// known what is in it.
    pub files: Option<(usize, usize)>,
    /// Peers that are connected.
    pub peers: usize,
    /// Those of them that have all of it.
    pub seeds: usize,
    /// Bytes per second that are sent.
    pub up_speed: u64,
    /// Bytes sent, with those before a restart.
    pub uploaded: u64,
    /// Bytes of the files that are wanted, whether they are there or not. The
    /// ratio is counted by them. 0 until it is known what is in it.
    pub size: u64,
    /// For how long it has been complete and sending, with the time before a
    /// restart. In whole seconds.
    pub seeded: Duration,
    /// Complete, and the user has paused the sending.
    pub is_seeding_paused: bool,
    /// Complete, and why it does not send any more.
    pub seeding_end: Option<SeedingEnd>,
    pub trouble: Option<TorrentTrouble>,
    /// Its pieces are downloaded in the order of the files.
    pub is_sequential: bool,
    /// What is set for it alone ([`crate::CoreHandle::set_torrent_limits`]).
    pub limits: TorrentLimits,
}

impl TorrentFacts {
    /// How many times it has sent the files that are wanted. The limit for
    /// that goes by the same number. `None` if no file is wanted, or only
    /// empty ones.
    pub fn ratio(&self) -> Option<f64> {
        session::ratio(self.uploaded, self.size)
    }

    pub fn is_seeding(&self) -> bool {
        self.stage == TorrentStage::Seeding
    }

    /// `is_complete`: the job is. `size`: that of the files that are wanted,
    /// if it is known.
    pub(crate) fn of(
        meta: &TorrentMeta,
        live: Option<&Self>,
        is_complete: bool,
        size: Option<u64>,
    ) -> Self {
        let live = live.cloned().unwrap_or_else(|| Self {
            uploaded: meta.uploaded,
            seeded: Duration::from_secs(meta.seeded),
            ..Self::default()
        });
        let count = meta.files.count();
        Self {
            info_hash: meta.info_hash.clone(),
            size: size.unwrap_or(0),
            files: (count > 0).then(|| (meta.files.wanted().count(), count)),
            is_seeding_paused: is_complete && meta.seeding == Seeding::Paused,
            seeding_end: match meta.seeding {
                Seeding::Over(end) if is_complete => Some(end),
                _ => None,
            },
            is_sequential: meta.sequential,
            limits: TorrentLimits::of(meta),
            ..live
        }
    }

    /// What the session says of it now.
    pub(crate) fn live(stats: &TorrentStats, trouble: Option<TorrentTrouble>) -> Self {
        let percent = |done: u32, total: u32| {
            let percent = u64::from(done) * 100 / u64::from(total.max(1));
            u8::try_from(percent).unwrap_or(100)
        };
        let stage = match stats.state {
            TorrentState::GettingDetails(search) => TorrentStage::GettingDetails {
                percent: match search {
                    DetailsSearch::Asking { percent, .. } => percent,
                    _ => 0,
                },
            },
            TorrentState::Checking { done, total } => TorrentStage::Checking {
                percent: percent(done, total),
                checked: done,
                pieces: total,
            },
            TorrentState::Downloading => TorrentStage::Downloading,
            TorrentState::Seeding => TorrentStage::Seeding,
            _ => TorrentStage::Idle,
        };
        Self {
            stage,
            peers: stats.peers,
            seeds: stats.seeds,
            up_speed: stats.up_speed,
            uploaded: stats.total_uploaded,
            seeded: Duration::from_secs(stats.seeding.as_secs()),
            trouble,
            ..Self::default()
        }
    }

    /// Whether this is news that does not wait for its second: something
    /// else than a number that has moved.
    pub(crate) fn is_other_than(&self, told: &Self) -> bool {
        let stage = |facts: &Self| match facts.stage {
            TorrentStage::GettingDetails { .. } => TorrentStage::GettingDetails { percent: 0 },
            TorrentStage::Checking { pieces, .. } => TorrentStage::Checking {
                percent: 0,
                checked: 0,
                pieces,
            },
            stage => stage,
        };
        stage(self) != stage(told) || self.trouble != told.trouble
    }
}

/// Everything about one torrent ([`crate::CoreHandle::torrent`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TorrentDetails {
    pub info: TorrentInfo,
    /// The same files as in [`TorrentInfo::files`], in the same order.
    pub files: Vec<TorrentFileState>,
    /// Who is connected.
    pub peers: Vec<TorrentPeer>,
    /// The trackers, and then the DHT if the torrent looks there. While it
    /// does not run, all of them are [`TorrentCondition::Waiting`].
    pub trackers: Vec<TorrentTracker>,
    /// Which bytes of the torrent are there, all files one after the other as
    /// far as [`TorrentDetails::length`]. The same kind of ranges as in
    /// [`crate::JobProgress::ranges`]; no peer writes at the end of one.
    pub ranges: Vec<JobRange>,
    /// The bytes of the torrent, with what fills its pieces up.
    pub length: u64,
    /// Where others can connect to this app, while a torrent has run. The
    /// port is another than that in the settings if that was taken.
    pub listens_at: Option<SocketAddr>,
    /// What is set for this torrent alone. Where that is `None` the general
    /// limit counts alone.
    pub limits: TorrentLimits,
    /// What comes of that and the general limits, for now.
    pub in_force: LimitsInForce,
}

/// How far a file of a torrent is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TorrentFileState {
    /// As in [`TorrentEntry::index`].
    pub index: usize,
    pub length: u64,
    /// Bytes of it that are there and have passed their check.
    pub has: u64,
    pub priority: FilePriority,
}

/// Somebody who is connected.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TorrentPeer {
    pub address: SocketAddr,
    /// Who named it.
    pub source: PeerSource,
    /// The program it uses, if it says so.
    pub client: Option<String>,
    /// How much of the torrent it has.
    pub percent: u8,
    /// Bytes of the files that have come from it since it is connected.
    pub downloaded: u64,
    /// Bytes per second that come from it.
    pub down_speed: u64,
    /// Bytes per second that go to it.
    pub up_speed: u64,
    /// It has one of the upload slots, and gets what it asks for.
    pub is_served: bool,
}

/// A tracker, or the DHT.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TorrentTracker {
    /// Scheme and host, or `DHT`.
    pub name: String,
    pub condition: TorrentCondition,
    /// How long until it is asked again.
    pub next: Option<Duration>,
}

/// How a tracker has answered last.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TorrentCondition {
    /// It has not been asked: that is so for those behind one that works, as
    /// long as that names enough peers.
    Waiting,
    Working {
        /// How many peers it has named.
        peers: usize,
    },
    /// No answer that could be used, and why.
    NotAnswering(String),
    /// It says that it does not serve this torrent, and why.
    Refused(String),
}

impl TorrentDetails {
    /// `have`: the pieces that are there. `None` if nobody knows.
    pub(crate) fn of(metainfo: &Metainfo, marks: &Marks, have: Option<&Bitfield>) -> Self {
        let info = metainfo.info();
        let mut details = Self {
            info: TorrentInfo::of(metainfo),
            length: info.total_length(),
            ..Self::default()
        };
        let waiting = |name: &String| TorrentTracker {
            name: name.clone(),
            condition: TorrentCondition::Waiting,
            next: None,
        };
        details.trackers = details.info.trackers.iter().map(waiting).collect();
        let layout = Layout::new(info);
        let files = details.info.files.iter();
        details.files = files
            .map(|entry| TorrentFileState {
                index: entry.index,
                length: entry.length,
                has: have.map_or(0, |have| bytes_of(info, &layout, entry.index, have)),
                priority: marks
                    .0
                    .get(entry.index)
                    .map_or(FilePriority::Skip, |mark| mark.priority()),
            })
            .collect();
        details.ranges = have.map(|have| ranges(info, have)).unwrap_or_default();
        details
    }

    /// A torrent of which only the link is known.
    pub(crate) fn nameless(info_hash: &str, name: Option<String>) -> Self {
        Self {
            info: TorrentInfo {
                name: name.unwrap_or_default(),
                info_hash: info_hash.to_owned(),
                ..TorrentInfo::default()
            },
            ..Self::default()
        }
    }

    /// Who is there, as the session says it.
    pub(crate) fn met(&mut self, peers: Vec<PeerInfo>, trackers: Vec<TrackerInfo>, pieces: u32) {
        let peer = |peer: PeerInfo| TorrentPeer {
            address: peer.address,
            source: peer.source,
            downloaded: peer.downloaded,
            percent: match peer.is_seed {
                true => 100,
                false => u8::try_from(u64::from(peer.pieces) * 100 / u64::from(pieces.max(1)))
                    .unwrap_or(100),
            },
            client: peer.client,
            down_speed: peer.down_speed,
            up_speed: peer.up_speed,
            is_served: peer.is_served,
        };
        self.peers = peers.into_iter().map(peer).collect();
        self.trackers = trackers.into_iter().map(tracker).collect();
    }
}

fn tracker(info: TrackerInfo) -> TorrentTracker {
    let (condition, next) = match info.state {
        TrackerState::Working { peers, next, .. } => {
            (TorrentCondition::Working { peers }, Some(next))
        }
        TrackerState::Failed {
            reason,
            is_refusal,
            next,
        } => match is_refusal {
            true => (TorrentCondition::Refused(reason), Some(next)),
            false => (TorrentCondition::NotAnswering(reason), Some(next)),
        },
        _ => (TorrentCondition::Waiting, None),
    };
    TorrentTracker {
        name: info.name.to_string(),
        condition,
        next,
    }
}

/// Whether every tracker has said that it does not serve the torrent. Not for
/// one without trackers.
pub(crate) fn all_refuse(trackers: &[TrackerInfo]) -> bool {
    let mut asked = trackers
        .iter()
        .filter(|tracker| matches!(tracker.name, PeerFinder::Tracker(_)))
        .map(|tracker| {
            matches!(
                tracker.state,
                TrackerState::Failed {
                    is_refusal: true,
                    ..
                }
            )
        })
        .peekable();
    asked.peek().is_some() && asked.all(|refuses| refuses)
}

/// The bytes of a file that are in pieces that are there.
fn bytes_of(info: &Info, layout: &Layout, file: usize, have: &Bitfield) -> u64 {
    let Some(entry) = info.files().get(file) else {
        return 0;
    };
    let (start, end) = (entry.offset(), entry.offset() + entry.length());
    let pieces = layout.pieces_of(file).filter(|piece| have.get(*piece));
    let bytes = pieces.map(|piece| {
        let from = u64::from(piece) * info.piece_length();
        let to = from.saturating_add(info.piece_length()).min(end);
        to.saturating_sub(from.max(start))
    });
    bytes.sum()
}

/// The pieces that are there as ranges of bytes, a few at the most.
fn ranges(info: &Info, have: &Bitfield) -> Vec<JobRange> {
    let mut ranges: Vec<JobRange> = Vec::new();
    for piece in have.iter() {
        let start = u64::from(piece) * info.piece_length();
        let end = start
            .saturating_add(info.piece_length())
            .min(info.total_length());
        match ranges.last_mut().filter(|last| last.end == start) {
            Some(last) => last.end = end,
            None => ranges.push(JobRange {
                start,
                end,
                is_writing: false,
            }),
        }
    }
    close_gaps(&mut ranges);
    ranges
}
