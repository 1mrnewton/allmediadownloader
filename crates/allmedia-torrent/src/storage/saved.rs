//! What was known about the pieces when the app was last running.
//!
//! ```text
//! "AMDSTATE"            8 bytes
//! version, here 2       4 bytes, big-endian as every number here
//! info-hash            20 bytes
//! number of files       8 bytes
//! stamp of the side file, then of each file, each:
//!   what it is          1 byte: 0 not there, 1 in the side file,
//!                               2 there, 3 there but without a time
//!   length              8 bytes
//!   last change         8 bytes of seconds since 1970, signed,
//!                       and 4 of nanoseconds
//! the pieces that are known, whether they were there or not,
//! and those that were there, each as in a `bitfield` message
//! SHA-1 of all that    20 bytes
//! ```

use std::fs::Metadata;
use std::time::UNIX_EPOCH;

use super::pieces::Found;
use super::{Layout, Span};
use crate::InfoHash;
use crate::peer::Bitfield;

const MAGIC: &[u8; 8] = b"AMDSTATE";
const VERSION: u32 = 2;
const STAMP: usize = 1 + 8 + 8 + 4;

/// What the disk says about one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stamp {
    Absent,
    /// Its bytes are in the side file.
    Parked,
    /// The file is there and was last changed at this time.
    Changed {
        length: u64,
        seconds: i64,
        nanos: u32,
    },
    /// The file is there, and the disk keeps no times, or somebody else has
    /// changed it.
    Timeless,
}

impl Stamp {
    pub(super) fn of(found: Option<&Metadata>) -> Self {
        let Some(found) = found else {
            return Self::Absent;
        };
        let Ok(changed) = found.modified() else {
            return Self::Timeless;
        };
        let (since, sign) = match changed.duration_since(UNIX_EPOCH) {
            Ok(after) => (after, 1),
            Err(before) => (before.duration(), -1),
        };
        // Compared only with one made the same way, so it does not matter
        // that nanoseconds before 1970 count backwards.
        Self::Changed {
            length: found.len(),
            seconds: sign * i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
            nanos: since.subsec_nanos(),
        }
    }

    /// How long the file is, if that is known.
    pub(super) fn length(self) -> Option<u64> {
        match self {
            Self::Changed { length, .. } => Some(length),
            Self::Absent | Self::Parked | Self::Timeless => None,
        }
    }

    fn to_bytes(self) -> [u8; STAMP] {
        let (kind, length, seconds, nanos) = match self {
            Self::Absent => (0, 0, 0, 0),
            Self::Parked => (1, 0, 0, 0),
            Self::Changed {
                length,
                seconds,
                nanos,
            } => (2, length, seconds, nanos),
            Self::Timeless => (3, 0, 0, 0),
        };
        let mut bytes = [0; STAMP];
        bytes[0] = kind;
        bytes[1..9].copy_from_slice(&length.to_be_bytes());
        bytes[9..17].copy_from_slice(&seconds.to_be_bytes());
        bytes[17..].copy_from_slice(&nanos.to_be_bytes());
        bytes
    }

    fn from_bytes(bytes: &[u8; STAMP]) -> Option<Self> {
        let (kind, mut rest) = bytes.split_first()?;
        Some(match kind {
            0 => Self::Absent,
            1 => Self::Parked,
            2 => Self::Changed {
                length: u64::from_be_bytes(take(&mut rest)?),
                seconds: i64::from_be_bytes(take(&mut rest)?),
                nanos: u32::from_be_bytes(take(&mut rest)?),
            },
            3 => Self::Timeless,
            _ => return None,
        })
    }

    /// True if nobody touched the file between two looks at it.
    fn is_untouched_since(self, then: Self) -> bool {
        matches!(self, Self::Changed { .. }) && self == then
    }
}

/// The files of a torrent at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Saved {
    /// The side file.
    pub(super) parts: Stamp,
    pub(super) files: Vec<Stamp>,
}

impl Saved {
    /// The bytes to keep, with what was known about the pieces.
    pub(super) fn to_bytes(&self, info_hash: InfoHash, found: &Found) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_be_bytes());
        bytes.extend_from_slice(info_hash.as_bytes());
        bytes.extend_from_slice(&(self.files.len() as u64).to_be_bytes());
        for stamp in std::iter::once(&self.parts).chain(&self.files) {
            bytes.extend_from_slice(&stamp.to_bytes());
        }
        bytes.extend_from_slice(found.known().as_bytes());
        bytes.extend_from_slice(found.have().as_bytes());
        let hash = InfoHash::of(&bytes);
        bytes.extend_from_slice(hash.as_bytes());
        bytes
    }

    /// Reads what [`to_bytes`](Self::to_bytes) wrote. `None` for anything
    /// else, and for the state of another torrent. After the files come the
    /// pieces that were known, and those that were there.
    pub(super) fn from_bytes(
        bytes: &[u8],
        info_hash: InfoHash,
        layout: &Layout,
    ) -> Option<(Self, Bitfield, Bitfield)> {
        let (mut rest, hash) = bytes.split_last_chunk::<{ InfoHash::LEN }>()?;
        if InfoHash::of(rest).as_bytes() != hash
            || take(&mut rest)? != *MAGIC
            || u32::from_be_bytes(take(&mut rest)?) != VERSION
            || take(&mut rest)? != *info_hash.as_bytes()
            || u64::from_be_bytes(take(&mut rest)?) != layout.file_count() as u64
        {
            return None;
        }
        let parts = Stamp::from_bytes(&take(&mut rest)?)?;
        let files = (0..layout.file_count())
            .map(|_| Stamp::from_bytes(&take(&mut rest)?))
            .collect::<Option<_>>()?;
        let count = layout.piece_count();
        let (known, have) = rest.split_at_checked(Bitfield::bytes_for(count))?;
        let known = Bitfield::from_bytes(known, count).ok()?;
        let have = Bitfield::from_bytes(have, count).ok()?;
        Some((Self { parts, files }, known, have))
    }

    /// True if the bytes of a file are where they were `then`, and nobody
    /// touched them.
    pub(super) fn is_as_in(&self, then: &Self, file: usize) -> bool {
        match (self.files[file], then.files[file]) {
            (Stamp::Parked, Stamp::Parked) => self.parts.is_untouched_since(then.parts),
            (now, then) => now.is_untouched_since(then),
        }
    }

    /// True if something is at the place of a file.
    pub(super) fn is_there(&self, file: usize) -> bool {
        !matches!(self.files[file], Stamp::Absent | Stamp::Parked)
    }

    /// True if a file has a place of its own, now and `then`, and nobody
    /// touched it.
    pub(super) fn is_same_file(&self, then: &Self, file: usize) -> bool {
        self.files[file].is_untouched_since(then.files[file])
    }

    /// As [`is_as_in`](Self::is_as_in), or the file was missing and is missing
    /// still.
    pub(super) fn is_as_it_was(&self, then: &Self, file: usize) -> bool {
        let both = (self.files[file], then.files[file]);
        both == (Stamp::Absent, Stamp::Absent) || self.is_as_in(then, file)
    }

    /// True if a file is long enough to have this part of it, and not too
    /// long; `length` is what it should have. A state can have been saved
    /// after somebody cut a file short.
    pub(super) fn reaches(&self, span: &Span, length: u64) -> bool {
        match self.files[span.file] {
            Stamp::Changed { length: found, .. } => reaches(found, span.range.end, length),
            Stamp::Parked => true,
            Stamp::Absent | Stamp::Timeless => false,
        }
    }
}

/// True if a file with `found` bytes has all bytes before `end`, when it
/// should have `length`. What is too much at the end of a file makes the part
/// at its end wrong, or nothing would ever take it away.
pub(super) fn reaches(found: u64, end: u64, length: u64) -> bool {
    found >= end && (end < length || found == length)
}

/// Takes `N` bytes off the front.
fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (taken, rest) = bytes.split_first_chunk::<N>()?;
    *bytes = rest;
    Some(*taken)
}
