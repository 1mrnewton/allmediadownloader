//! Which disk a folder is on, to know it again at the next run. Where a disk
//! was connected there can be a folder also without it, and a finished file
//! that isn't in that one is not gone.

use std::{
    fmt,
    fs::Metadata,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// The first word of a note about a disk. Another version may write others.
const FIRST: &str = "disk-1";

/// The top folder of a disk, which is all that stays the same when the disk is
/// connected again: its number is given out anew each time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Disk {
    /// When it was made, in nanoseconds since 1970. FAT and exFAT say 1970 of
    /// each, so two of those can't be told apart.
    created: Option<u64>,
    /// Its number on the disk, which std tells on Unix alone.
    number: Option<u64>,
}

impl Disk {
    /// The disk that `folder` is on, or will be on once it is made. `None`:
    /// the system doesn't say anything that tells it from others.
    pub(crate) fn of(folder: &Path) -> Option<Self> {
        let disk = all(folder).next()?;
        (disk.created.is_some() || disk.number.is_some()).then_some(disk)
    }

    /// Whether this is the disk that `folder` is on, or has the place where
    /// that one is connected. What was saved there is out of sight then, and no
    /// other disk brings it back.
    pub(crate) fn is_at(self, folder: &Path) -> bool {
        all(folder).any(|disk| self.is(disk))
    }

    /// The time counts where it is known: a number goes to the next one when it
    /// is free.
    fn is(self, other: Self) -> bool {
        match (self.created, other.created) {
            (Some(own), Some(other)) => own == other,
            _ => self.number.is_some() && self.number == other.number,
        }
    }

    /// Reads what [`Self::fmt`] has written.
    pub(crate) fn read(text: &str) -> Option<Self> {
        let words: Vec<_> = text.split_whitespace().collect();
        let [FIRST, created, number] = words[..] else {
            return None;
        };
        let value = |word: &str| match word {
            "-" => Some(None),
            word => word.parse().ok().map(Some),
        };
        Some(Self {
            created: value(created)?,
            number: value(number)?,
        })
    }
}

impl fmt::Display for Disk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let word = |value: Option<u64>| value.map_or("-".to_owned(), |value| value.to_string());
        writeln!(f, "{FIRST} {} {}", word(self.created), word(self.number))
    }
}

/// The disk of `folder`, the one that has the place where it is connected, and
/// so on.
fn all(folder: &Path) -> impl Iterator<Item = Disk> {
    let there = folder.ancestors().find(|path| path.is_dir());
    // Links can lead to another disk.
    let mut there = there.and_then(|path| std::fs::canonicalize(path).ok());
    std::iter::from_fn(move || {
        let (disk, top) = top(there.as_deref()?)?;
        there = top.parent().map(Path::to_owned);
        Some(disk)
    })
}

/// The top folder of the disk that `folder` is on, which has no links in it.
fn top(folder: &Path) -> Option<(Disk, PathBuf)> {
    let disk = number_of_disk(&std::fs::metadata(folder).ok()?);
    let on_disk = folder.ancestors().map_while(|path| {
        let found = std::fs::metadata(path).ok()?;
        (number_of_disk(&found) == disk).then_some((found, path))
    });
    let (found, path) = on_disk.last()?;
    let created = found.created().ok();
    let created = created.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    let id = Disk {
        created: created.and_then(|since| u64::try_from(since.as_nanos()).ok()),
        number: number(&found),
    };
    Some((id, path.to_owned()))
}

#[cfg(unix)]
fn number(found: &Metadata) -> Option<u64> {
    Some(std::os::unix::fs::MetadataExt::ino(found))
}

#[cfg(not(unix))]
fn number(_: &Metadata) -> Option<u64> {
    None
}

/// Good for as long as the disk is connected.
#[cfg(unix)]
fn number_of_disk(found: &Metadata) -> Option<u64> {
    Some(std::os::unix::fs::MetadataExt::dev(found))
}

#[cfg(not(unix))]
fn number_of_disk(_: &Metadata) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_folder_is_on_the_disk_that_it_will_be_made_on() {
        let here = std::env::current_dir().unwrap();
        let disk = Disk::of(&here).unwrap();
        assert_eq!(Disk::of(&here.join("not/there")), Some(disk));
        assert!(disk.is_at(&here.join("not/there")));
        let other = Disk {
            created: disk.created.map(|time| time ^ 1),
            number: disk.number.map(|number| number ^ 1),
        };
        assert!(!other.is_at(&here));
    }

    #[test]
    fn the_time_counts_before_the_number() {
        let disk = |created, number| Disk { created, number };
        for (own, other, is_same) in [
            (disk(Some(5), Some(2)), disk(Some(5), Some(3)), true),
            (disk(Some(5), Some(2)), disk(Some(6), Some(2)), false),
            (disk(None, Some(2)), disk(Some(6), Some(2)), true),
            (disk(None, None), disk(None, None), false),
        ] {
            assert_eq!(own.is(other), is_same, "{own:?} {other:?}");
            assert_eq!(Disk::read(&own.to_string()), Some(own));
        }
        for broken in ["", "disk-1", "disk-1 5", "disk-2 5 2", "disk-1 x 2"] {
            assert_eq!(Disk::read(broken), None, "{broken:?}");
        }
    }
}
