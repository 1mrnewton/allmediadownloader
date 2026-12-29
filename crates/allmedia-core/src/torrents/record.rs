//! What is saved with the job of a torrent, in its [`crate::meta::JobMeta`].

use std::time::Duration;

use allmedia_settings::{RatioLimit, TimeLimit, Values};
use allmedia_torrent::{Info, InfoHash, picker::Priority, session, storage::Selection};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::facts::{FilePriority, SeedingEnd};

/// When a torrent stops uploading, instead of what the settings say
/// ([`crate::Choice::Torrent`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedLimit {
    pub ratio: RatioLimit,
    pub time: TimeLimit,
}

impl SeedLimit {
    /// The one in the settings.
    pub fn of(settings: &Values) -> Self {
        Self {
            ratio: settings.seed_ratio,
            time: settings.seed_time,
        }
    }

    pub(crate) fn for_session(self) -> session::SeedLimit {
        session::SeedLimit {
            ratio: self.ratio.ratio(),
            time: self.time.time(),
        }
    }
}

/// A file of a torrent, as the user wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileMark {
    /// Not wanted, and it never was: whatever is at its place is not the
    /// torrent's.
    Never,
    /// Not wanted any more. Some of it may have been written.
    Dropped,
    Low,
    Normal,
    High,
    /// No file at all: it only fills a piece up.
    Padding,
}

impl FileMark {
    const LETTERS: [(Self, char); 6] = [
        (Self::Never, '-'),
        (Self::Dropped, 'd'),
        (Self::Low, 'l'),
        (Self::Normal, 'n'),
        (Self::High, 'h'),
        (Self::Padding, 'p'),
    ];

    pub(crate) fn is_wanted(self) -> bool {
        matches!(self, Self::Low | Self::Normal | Self::High)
    }

    /// Whether the torrent may have written it.
    pub(crate) fn is_ours(self) -> bool {
        self.is_wanted() || self == Self::Dropped
    }

    pub(crate) fn priority(self) -> FilePriority {
        match self {
            Self::Never | Self::Dropped | Self::Padding => FilePriority::Skip,
            Self::Low => FilePriority::Low,
            Self::Normal => FilePriority::Normal,
            Self::High => FilePriority::High,
        }
    }

    /// The same file after the user has said how much they want it.
    pub(crate) fn set(self, priority: FilePriority) -> Self {
        match priority {
            _ if self == Self::Padding => self,
            FilePriority::Skip if self.is_ours() => Self::Dropped,
            FilePriority::Skip => Self::Never,
            FilePriority::Low => Self::Low,
            FilePriority::Normal => Self::Normal,
            FilePriority::High => Self::High,
        }
    }
}

/// One for each file of the torrent, in its order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Marks(pub(crate) Vec<FileMark>);

impl Marks {
    /// All files of a torrent.
    pub(crate) fn all(info: &Info) -> Self {
        let mark = |file: &allmedia_torrent::metainfo::File| match file.is_padding() {
            true => FileMark::Padding,
            false => FileMark::Normal,
        };
        Self(info.files().iter().map(mark).collect())
    }

    /// These files of those that are there now, and no other.
    pub(crate) fn only(&self, chosen: &[usize]) -> Self {
        let mark = |(at, mark): (usize, &FileMark)| match chosen.contains(&at) {
            _ if *mark == FileMark::Padding => FileMark::Padding,
            true => FileMark::Normal,
            false => FileMark::Never,
        };
        Self(self.0.iter().enumerate().map(mark).collect())
    }

    /// None of them, and none of them is the torrent's.
    pub(crate) fn none(&self) -> Self {
        self.only(&[])
    }

    pub(crate) fn is_file(&self, at: usize) -> bool {
        (self.0.get(at)).is_some_and(|mark| *mark != FileMark::Padding)
    }

    /// How many files there are, without the padding.
    pub(crate) fn count(&self) -> usize {
        let is_file = |mark: &&FileMark| **mark != FileMark::Padding;
        self.0.iter().filter(is_file).count()
    }

    pub(crate) fn wanted(&self) -> impl Iterator<Item = usize> {
        let marks = self.0.iter().enumerate();
        marks.filter_map(|(at, mark)| mark.is_wanted().then_some(at))
    }

    /// Whether a file is wanted here that was not in `before`.
    pub(crate) fn wants_more_than(&self, before: &Self) -> bool {
        let mut pairs = self.0.iter().zip(&before.0);
        pairs.any(|(now, then)| now.is_wanted() && !then.is_wanted())
    }

    pub(crate) fn selection(&self) -> Selection {
        Selection::only(self.wanted())
    }

    pub(crate) fn priorities(&self) -> Vec<Priority> {
        let priority = |mark: &FileMark| match mark.priority() {
            FilePriority::Skip => Priority::Skip,
            FilePriority::Low => Priority::Low,
            FilePriority::Normal => Priority::Normal,
            FilePriority::High => Priority::High,
        };
        self.0.iter().map(priority).collect()
    }

    /// The bytes of the wanted files.
    pub(crate) fn size(&self, info: &Info) -> u64 {
        let lengths = self.wanted().filter_map(|at| info.files().get(at));
        lengths.map(allmedia_torrent::metainfo::File::length).sum()
    }
}

/// A letter for each: a torrent can have thousands of files.
impl Serialize for Marks {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let letter = |mark: &FileMark| {
            let known = FileMark::LETTERS.iter().find(|(known, _)| known == mark);
            known.map(|(_, letter)| *letter)
        };
        to.collect_str(&self.0.iter().filter_map(letter).collect::<String>())
    }
}

impl<'de> Deserialize<'de> for Marks {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let mark = |letter: char| {
            let known = FileMark::LETTERS.iter().find(|(_, known)| *known == letter);
            known.map(|(mark, _)| *mark)
        };
        let marks = String::deserialize(from)?.chars().map(mark).collect();
        Option::<Vec<_>>::map(marks, Self)
            .ok_or_else(|| serde::de::Error::custom("not a mark of a file"))
    }
}

/// Whether a torrent that is complete goes on sending.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Seeding {
    #[default]
    On,
    /// The user has paused it.
    Paused,
    Over(SeedingEnd),
}

/// What is known about the torrent of a job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct TorrentMeta {
    /// In hexadecimal digits.
    pub(crate) info_hash: String,
    /// Empty until it is known what is in the torrent.
    pub(crate) files: Marks,
    pub(crate) sequential: bool,
    /// `None`: as in the settings.
    pub(crate) seed_limit: Option<SeedLimit>,
    /// Its files were there and complete when it was added, so they are not
    /// the torrent's to delete.
    pub(crate) is_adopted: bool,
    /// Its files are in a folder of their own, because their name was taken
    /// in the folder of the job.
    pub(crate) is_apart: bool,
    /// The session has its files open to write, or had when the app was cut
    /// off: what was saved about them is not the last word.
    pub(crate) is_open: bool,
    pub(crate) seeding: Seeding,
    /// Bytes sent, in all runs.
    pub(crate) uploaded: u64,
    /// Bytes of pieces that were there at the end of the last run: what the
    /// ratio is counted by.
    pub(crate) has: u64,
    /// Seconds of sending while it was complete, in all runs.
    pub(crate) seeded: u64,
}

impl TorrentMeta {
    pub(crate) fn new(info_hash: InfoHash) -> Self {
        Self {
            info_hash: info_hash.to_string(),
            ..Self::default()
        }
    }

    pub(crate) fn is(&self, info_hash: InfoHash) -> bool {
        self.info_hash == info_hash.to_string()
    }

    /// Takes in what a run has counted.
    pub(crate) fn note(&mut self, numbers: Numbers) {
        self.uploaded = numbers.uploaded;
        self.has = numbers.has;
        self.seeded = numbers.seeded.as_secs();
    }
}

/// The counters of a torrent, with its earlier runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Numbers {
    pub(crate) uploaded: u64,
    pub(crate) has: u64,
    pub(crate) seeded: Duration,
    /// Bytes of wanted pieces that are not there. `None` while nobody has
    /// looked.
    pub(crate) missing: Option<u64>,
}

impl Numbers {
    pub(crate) fn of(stats: &session::TorrentStats) -> Self {
        // Before the check nothing is known, and a torrent wants something.
        let is_known = stats.bytes_wanted > 0 || stats.is_complete;
        Self {
            uploaded: stats.total_uploaded,
            has: stats.bytes_have,
            seeded: stats.seeding,
            missing: is_known.then(|| stats.bytes_wanted.saturating_sub(stats.bytes_have)),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_file_that_was_wanted_stays_the_torrents() {
        use FileMark::{Dropped, High, Never, Normal, Padding};
        use FilePriority as P;
        assert_eq!(Never.set(P::Skip), Never);
        assert_eq!(Normal.set(P::Skip), Dropped);
        assert_eq!(Dropped.set(P::Skip), Dropped);
        assert_eq!(Dropped.set(P::High), High);
        assert_eq!(Padding.set(P::High), Padding);
        assert!(!Never.is_ours() && !Padding.is_ours() && Dropped.is_ours());
    }

    #[test]
    fn the_marks_are_a_letter_each() {
        let letters: String = FileMark::LETTERS.iter().map(|(_, letter)| letter).collect();
        let text = format!("\"{letters}\"");
        let marks: Marks = serde_json::from_str(&text).unwrap();
        assert_eq!(marks.0.len(), FileMark::LETTERS.len());
        assert_eq!(serde_json::to_string(&marks).unwrap(), text);
        assert!(serde_json::from_str::<Marks>("\"nx\"").is_err());
    }

    #[test]
    fn choosing_leaves_the_padding_alone() {
        use FileMark::{Never, Normal, Padding};
        let all = Marks(vec![Normal, Padding, Normal]);
        assert_eq!(all.count(), 2);
        assert!(all.is_file(0) && !all.is_file(1) && !all.is_file(3));
        let one = all.only(&[2]);
        assert_eq!(one.0, [Never, Padding, Normal]);
        assert!(all.wants_more_than(&one) && !one.wants_more_than(&all));
        assert_eq!(one.wanted().collect::<Vec<_>>(), [2]);
    }
}
