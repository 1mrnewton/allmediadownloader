//! What is saved with the job of a torrent, in its [`crate::meta::JobMeta`].

use std::{collections::HashMap, fs::Metadata, path::PathBuf, time::Duration};

use allmedia_settings::{RatioLimit, TimeLimit, Values};
use allmedia_torrent::{
    Info, InfoHash,
    peer::Bitfield,
    picker::Priority,
    session,
    storage::{Note, Owner, Selection},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::facts::{FilePriority, SeedingEnd};
use crate::saved::{self, FileId};

/// When a torrent stops uploading, instead of what the settings say
/// ([`crate::Choice::Torrent`], [`crate::TorrentLimits`]).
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

    /// Without what this torrent has reached: with that it would end again as
    /// soon as it begins.
    pub(crate) fn beyond(mut self, torrent: &TorrentMeta) -> Self {
        let has_sent = |ratio: f64| torrent.uploaded as f64 >= ratio * torrent.has as f64;
        // If it has nothing, its files were gone when somebody looked. Or only
        // empty ones are wanted: that is enough for any ratio, and has ended it.
        let is_known = torrent.has > 0 || torrent.seeding == Seeding::Over(SeedingEnd::Ratio);
        if is_known && self.ratio.ratio().is_some_and(has_sent) {
            self.ratio.on = false;
        }
        let seeded = Duration::from_secs(torrent.seeded);
        if self.time.time().is_some_and(|time| seeded >= time) {
            self.time.on = false;
        }
        self
    }

    pub(crate) fn for_session(self) -> session::SeedLimit {
        session::SeedLimit {
            ratio: self.ratio.ratio(),
            time: self.time.time(),
        }
    }
}

impl Default for SeedLimit {
    /// The one of settings that nobody has changed.
    fn default() -> Self {
        Self::of(&Values::default())
    }
}

/// A file of a torrent, as the user wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileMark {
    Unwanted,
    Low,
    Normal,
    High,
    /// No file at all: it only fills a piece up.
    Padding,
}

impl FileMark {
    const LETTERS: [(Self, char); 5] = [
        (Self::Unwanted, '-'),
        (Self::Low, 'l'),
        (Self::Normal, 'n'),
        (Self::High, 'h'),
        (Self::Padding, 'p'),
    ];

    pub(crate) fn is_wanted(self) -> bool {
        matches!(self, Self::Low | Self::Normal | Self::High)
    }

    pub(crate) fn priority(self) -> FilePriority {
        match self {
            Self::Unwanted | Self::Padding => FilePriority::Skip,
            Self::Low => FilePriority::Low,
            Self::Normal => FilePriority::Normal,
            Self::High => FilePriority::High,
        }
    }

    /// The same file after the user has said how much they want it.
    pub(crate) fn set(self, priority: FilePriority) -> Self {
        match priority {
            _ if self == Self::Padding => self,
            FilePriority::Skip => Self::Unwanted,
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
            false => FileMark::Unwanted,
        };
        Self(self.0.iter().enumerate().map(mark).collect())
    }

    pub(crate) fn is_file(&self, at: usize) -> bool {
        (self.0.get(at)).is_some_and(|mark| *mark != FileMark::Padding)
    }

    /// How many files there are, without the padding.
    pub(crate) fn count(&self) -> usize {
        let is_file = |mark: &&FileMark| **mark != FileMark::Padding;
        self.0.iter().filter(is_file).count()
    }

    pub(crate) fn is_wanted(&self, at: usize) -> bool {
        self.0.get(at).is_some_and(|mark| mark.is_wanted())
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

/// What the torrent has to do with what is at the place of a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Origin {
    /// Nothing, as far as anybody knows. Whatever is there is somebody else's.
    #[default]
    Unknown,
    /// The storage has made it, where nothing was. That a file is wanted and
    /// its place is free is not enough: somebody else can be the first.
    Made,
    /// The torrent has made it, and it was complete once. From then on it is
    /// the user's as well: it goes only if they want the files deleted.
    Whole,
    /// It was there and right before the torrent had it.
    Found,
}

impl Origin {
    const LETTERS: [(Self, char); 4] = [
        (Self::Unknown, '-'),
        (Self::Made, 'm'),
        (Self::Whole, 'w'),
        (Self::Found, 'f'),
    ];
}

/// One for each file of the torrent, in its order. Those after the last are
/// not known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Origins(Vec<Origin>);

impl Origins {
    pub(crate) fn of(&self, file: usize) -> Origin {
        self.0.get(file).copied().unwrap_or_default()
    }

    pub(crate) fn set(&mut self, file: usize, origin: Origin) {
        if self.0.len() <= file {
            self.0.resize(file + 1, Origin::Unknown);
        }
        self.0[file] = origin;
    }

    /// Takes in what was noted while a run went on, and not saved with the
    /// job if that was cut off. Whether such a file is still there is for the
    /// [proof](Proof) to say.
    pub(crate) fn note(&mut self, proofs: &Proofs) {
        for (file, proof) in proofs {
            let is_news = match self.of(*file) {
                Origin::Unknown | Origin::Made => true,
                // The complete one had gone, and another was being made.
                Origin::Whole => *proof == Proof::Making,
                Origin::Found => false,
            };
            if is_news {
                self.set(*file, proof.origin());
            }
        }
    }

    /// What the storage may do with the files.
    pub(crate) fn owners(&self) -> impl Iterator<Item = Owner> {
        self.0.iter().map(|origin| match origin {
            Origin::Unknown => Owner::Unknown,
            Origin::Made | Origin::Whole => Owner::Torrent,
            Origin::Found => Owner::User,
        })
    }

    /// These files are complete now.
    pub(crate) fn note_whole(&mut self, files: impl IntoIterator<Item = usize>) {
        for file in files {
            if self.of(file) == Origin::Made {
                self.set(file, Origin::Whole);
            }
        }
    }

    /// How things are at the end of a run. A file that is not there was never
    /// made, or somebody has taken it away: what comes to its place now is not
    /// the torrent's.
    pub(crate) fn note_end(&mut self, files: &OnDisk) {
        self.note_whole(files.whole.iter().copied());
        for file in &files.missing {
            if self.of(*file) != Origin::Unknown {
                self.set(*file, Origin::Unknown);
            }
        }
    }
}

impl FromIterator<(usize, Origin)> for Origins {
    fn from_iter<T: IntoIterator<Item = (usize, Origin)>>(files: T) -> Self {
        let mut origins = Self::default();
        for (file, origin) in files {
            origins.set(file, origin);
        }
        origins
    }
}

/// Tells a file that the torrent has made from any other that has its place
/// later. It is saved at once, so it is good after a crash too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Proof {
    /// It was about to be made, and nothing was there. The app was cut off
    /// before there was more to say, so nothing is in it if it is there.
    Making,
    Made(FileId),
    /// All of it was there, and this is how the torrent has left it.
    Whole(saved::FileMark),
}

/// Files that have changed, and how they were when the user was told so.
pub(crate) type Told = Vec<(usize, saved::FileMark)>;

/// Those that there are, by the number of the file.
pub(crate) type Proofs = HashMap<usize, Proof>;

impl Proof {
    pub(crate) fn of(note: Note<'_>) -> Self {
        match note {
            Note::Making => Self::Making,
            Note::Made(found) => Self::Made(FileId::of(found)),
            Note::Whole(found) => Self::Whole(saved::FileMark::of(found)),
        }
    }

    pub(crate) fn origin(self) -> Origin {
        match self {
            Self::Making | Self::Made(_) => Origin::Made,
            Self::Whole(_) => Origin::Whole,
        }
    }

    /// Whether this is the file, whatever has been written to it. One of which
    /// it is only known that it was about to be made has to be empty. If it is
    /// somebody else's all the same, there is nothing in it to be lost.
    pub(crate) fn is_of(self, found: &Metadata) -> bool {
        let id = match self {
            Self::Making => return found.is_file() && found.len() == 0,
            Self::Made(id) => id,
            Self::Whole(mark) => mark.id(),
        };
        found.is_file() && id.is(FileId::of(found))
    }

    /// Whether this is the file, complete and as the torrent has left it.
    pub(crate) fn is_whole(self, found: &Metadata) -> bool {
        matches!(self, Self::Whole(mark) if mark.is(saved::FileMark::of(found))) && found.is_file()
    }
}

/// What there is of the files of a torrent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OnDisk {
    /// Those with all of their pieces.
    pub(crate) whole: Vec<usize>,
    /// Those that aren't there. None if their folder isn't either: it can be
    /// on a disk that is not connected.
    pub(crate) missing: Vec<usize>,
    /// The pieces that are there, if somebody has looked.
    pub(crate) have: Option<Bitfield>,
}

/// A letter for each: a torrent can have thousands of files.
fn write_letters<T: PartialEq, S: Serializer>(
    known: &[(T, char)],
    items: &[T],
    to: S,
) -> Result<S::Ok, S::Error> {
    let letter = |item: &T| known.iter().find(|(known, _)| known == item);
    let letters = items.iter().filter_map(letter).map(|(_, letter)| *letter);
    to.collect_str(&letters.collect::<String>())
}

fn read_letters<'de, T: Copy, D: Deserializer<'de>>(
    known: &[(T, char)],
    from: D,
) -> Result<Vec<T>, D::Error> {
    let item = |letter: char| known.iter().find(|(_, known)| *known == letter);
    let items = String::deserialize(from)?;
    let items = items.chars().map(|letter| Some(item(letter)?.0)).collect();
    Option::ok_or_else(items, || serde::de::Error::custom("not a mark of a file"))
}

impl Serialize for Marks {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        write_letters(&FileMark::LETTERS, &self.0, to)
    }
}

impl<'de> Deserialize<'de> for Marks {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        read_letters(&FileMark::LETTERS, from).map(Self)
    }
}

impl Serialize for Origins {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        write_letters(&Origin::LETTERS, &self.0, to)
    }
}

impl<'de> Deserialize<'de> for Origins {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        read_letters(&Origin::LETTERS, from).map(Self)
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
    /// Which of the files are the torrent's to delete.
    pub(crate) origins: Origins,
    pub(crate) sequential: bool,
    /// `None`: as in the settings.
    pub(crate) seed_limit: Option<SeedLimit>,
    /// Bytes per second, beside the general limit.
    pub(crate) download_limit: Option<u64>,
    pub(crate) upload_limit: Option<u64>,
    /// Its files are in a folder of their own, because their name was taken
    /// in the folder of the job.
    pub(crate) is_apart: bool,
    /// The folders of the torrent that were there before it, in the folder
    /// that it is in. It had its files there, and those folders are not its
    /// to delete.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) folders: Vec<PathBuf>,
    /// The session has its files open to write, or had when the app was cut
    /// off: what was saved about them is not the last word.
    pub(crate) is_open: bool,
    /// The files of which the user has heard that they have changed since they
    /// were downloaded. If they try again, those are downloaded anew where
    /// they are damaged.
    pub(crate) told: Told,
    pub(crate) seeding: Seeding,
    /// Bytes sent, in all runs.
    pub(crate) uploaded: u64,
    /// Bytes of pieces that were there at the end of the last run: what the
    /// ratio is counted by.
    pub(crate) has: u64,
    /// Seconds of sending while it was complete, in all runs.
    pub(crate) seeded: u64,
    /// The user has removed the job, with its files (`true`) or without. To
    /// look at those can take long, and the job goes after that. If the app is
    /// cut off before, the next start ends what was begun.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) removing: Option<bool>,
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
    fn only_a_limit_that_is_reached_is_switched_off() {
        let limit = |ratio: bool, time: bool| SeedLimit {
            ratio: RatioLimit {
                on: ratio,
                tenths: 15,
            },
            time: TimeLimit {
                on: time,
                minutes: 2,
            },
        };
        let torrent = |uploaded, has, seeded| TorrentMeta {
            uploaded,
            has,
            seeded,
            ..TorrentMeta::default()
        };
        let both = limit(true, true);
        assert_eq!(both.beyond(&torrent(149, 100, 119)), both);
        assert_eq!(both.beyond(&torrent(150, 100, 119)), limit(false, true));
        assert_eq!(both.beyond(&torrent(149, 100, 120)), limit(true, false));
        assert_eq!(both.beyond(&torrent(150, 100, 120)), limit(false, false));
        // Its files were not there when it was looked at last.
        let mut nothing = torrent(0, 0, 0);
        nothing.seeding = Seeding::Over(SeedingEnd::FilesGone);
        assert_eq!(both.beyond(&nothing), both);
        // All of its files are empty.
        nothing.seeding = Seeding::Over(SeedingEnd::Ratio);
        assert_eq!(both.beyond(&nothing), limit(false, true));
        let none = limit(false, false);
        assert_eq!(none.beyond(&torrent(150, 100, 120)), none);
    }

    #[test]
    fn what_the_torrent_has_made_is_known_until_it_is_gone() {
        use Origin::{Found, Made, Unknown, Whole};
        let mut origins = Origins(vec![Made, Made, Found, Whole]);
        let known = |origins: &Origins| [0, 1, 2, 3, 4].map(|file| origins.of(file));
        // The last two are complete, but not by the torrent's doing.
        origins.note_whole([1, 2, 4]);
        assert_eq!(known(&origins), [Made, Whole, Found, Whole, Unknown]);
        origins.note_end(&OnDisk {
            whole: vec![0, 2],
            missing: vec![1, 2, 9],
            have: None,
        });
        assert_eq!(known(&origins), [Whole, Unknown, Unknown, Whole, Unknown]);
        assert_eq!(origins.0.len(), 4, "nothing to say about others");
        origins.set(5, Made);
        let text = serde_json::to_string(&origins).unwrap();
        assert_eq!(text, "\"w--w-m\"");
        assert_eq!(serde_json::from_str::<Origins>(&text).unwrap(), origins);
        assert!(serde_json::from_str::<Origins>("\"x\"").is_err());
    }

    #[test]
    fn what_was_noted_adds_to_what_was_saved() {
        use Origin::{Found, Made, Unknown, Whole};
        let here = std::fs::metadata(std::env::current_exe().unwrap()).unwrap();
        let (made, whole) = (Note::Made(&here), Note::Whole(&here));
        let (made, whole) = (Proof::of(made), Proof::of(whole));
        let mut origins = Origins(vec![Unknown, Made, Whole, Found]);
        origins.note(&[(0, made), (1, whole), (2, made), (3, whole)].into());
        assert_eq!(origins.0, [Made, Whole, Whole, Found]);
        // Of the third there is only to say that it was to be made anew.
        origins.note(&[(2, Proof::Making), (3, Proof::Making), (4, Proof::Making)].into());
        assert_eq!(origins.0, [Made, Whole, Made, Found, Made]);

        assert!(made.is_of(&here) && whole.is_of(&here));
        assert!(whole.is_whole(&here) && !made.is_whole(&here));
        let folder = std::fs::metadata(std::env::temp_dir()).unwrap();
        assert!(!made.is_of(&folder) && !whole.is_whole(&folder));
        // There is something in it.
        assert!(!Proof::Making.is_of(&here) && !Proof::Making.is_of(&folder));
        for proof in [Proof::Making, made, whole] {
            let text = serde_json::to_string(&proof).unwrap();
            assert_eq!(serde_json::from_str::<Proof>(&text).unwrap(), proof);
        }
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
        use FileMark::{Normal, Padding, Unwanted};
        let all = Marks(vec![Normal, Padding, Normal]);
        assert_eq!(all.count(), 2);
        assert!(all.is_file(0) && !all.is_file(1) && !all.is_file(3));
        let one = all.only(&[2]);
        assert_eq!(one.0, [Unwanted, Padding, Normal]);
        assert!(all.wants_more_than(&one) && !one.wants_more_than(&all));
        assert_eq!(one.wanted().collect::<Vec<_>>(), [2]);
    }
}
