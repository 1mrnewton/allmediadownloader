//! Where the readers put what they find, and what bounds them.

use crate::Subtitles;
use crate::error::{At, Error, ErrorKind, Place};
use crate::model::{Cue, Text, Track};

/// How much of a file the readers take before they give up.
///
/// A file of this kind is a stranger's. The work grows only with its length,
/// and these keep what is made of it small.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The most cues, in all pieces of a track together. A cue that is
    /// repeated in several pieces, or in several samples of an MP4 file,
    /// counts each time.
    pub max_cues: usize,
    /// The longest a cue may be as it is written, marks and references
    /// included, in bytes.
    pub max_cue_bytes: usize,
    /// How deep the tags of a cue, or the elements of a TTML document, may
    /// be nested.
    pub max_depth: usize,
    /// The most memory the cues may take, in bytes.
    pub max_memory: usize,
}

impl Limits {
    /// 200 000 cues. A film has 1 500, and a day with a new line in every
    /// second has 86 400. Twice that leaves room for the repeats.
    pub const CUES: usize = 200_000;

    /// 16 KiB for one cue. Two full lines are a hundred letters, and even
    /// with a mark around every letter they stay below 2 KiB.
    pub const CUE_BYTES: usize = 16 * 1024;

    /// 64 tags. Real cues have three or four, and a TTML document adds five
    /// elements around them.
    pub const DEPTH: usize = 64;

    /// 128 MiB. A film's subtitles take one, and 200 000 cues of forty
    /// letters 110. Without this bound a text full of short marks would grow
    /// to twenty times its length.
    pub const MEMORY: usize = 128 * 1024 * 1024;
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_cues: Self::CUES,
            max_cue_bytes: Self::CUE_BYTES,
            max_depth: Self::DEPTH,
            max_memory: Self::MEMORY,
        }
    }
}

/// The latest time a cue may have, in milliseconds: three thousand years. Live
/// streams count from 1970, or from the year 0. A cue that is later is damaged,
/// and sums of a few such times stay far below what 64 bits hold.
pub(crate) const LATEST: i64 = 100_000_000_000_000;

/// A cue as a reader finds it.
#[derive(Debug)]
pub(crate) struct Found {
    /// In milliseconds. None when the text says nothing and the cue begins
    /// with the sample it is in.
    pub(crate) start: Option<i64>,
    /// The same: None when it ends with the sample.
    pub(crate) end: Option<i64>,
    pub(crate) text: Text,
}

/// What has been taken so far.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Tally {
    pub(crate) cues: usize,
    pub(crate) memory: usize,
    pub(crate) left_out: usize,
    pub(crate) first_left_out: Option<Place>,
}

#[derive(Debug)]
pub(crate) struct Sink {
    pub(crate) limits: Limits,
    /// The piece that is being read.
    pub(crate) piece: Option<usize>,
    pub(crate) found: Vec<Found>,
    pub(crate) tally: Tally,
    /// How many bytes were looked at, and cues compared, each as often as it
    /// happened. The tests hold the readers to linear work with it.
    #[cfg(test)]
    pub(crate) steps: usize,
    /// The cues that were added though words of them may be missing.
    #[cfg(test)]
    pub(crate) lost_words: Vec<At>,
}

impl Sink {
    pub(crate) fn new(limits: &Limits) -> Self {
        Self {
            limits: limits.clone(),
            piece: None,
            found: Vec::new(),
            tally: Tally::default(),
            #[cfg(test)]
            steps: 0,
            #[cfg(test)]
            lost_words: Vec::new(),
        }
    }

    /// Counts work, in the tests.
    #[inline]
    pub(crate) fn step(&mut self, _steps: usize) {
        #[cfg(test)]
        {
            self.steps += _steps;
        }
    }

    pub(crate) fn error(&self, at: At, kind: ErrorKind) -> Error {
        Error {
            place: Place {
                piece: self.piece,
                at,
            },
            kind,
        }
    }

    /// Counts a cue that cannot be read.
    pub(crate) fn leave_out(&mut self, at: At) {
        self.tally.left_out += 1;
        self.tally.first_left_out.get_or_insert(Place {
            piece: self.piece,
            at,
        });
    }

    /// Refuses a cue that is longer than the limit.
    pub(crate) fn check_length(&self, bytes: usize, at: At) -> Result<(), Error> {
        let limit = self.limits.max_cue_bytes;
        if bytes > limit {
            return Err(self.error(at, ErrorKind::CueTooLong { limit }));
        }
        Ok(())
    }

    /// Counts memory that is kept.
    pub(crate) fn take(&mut self, bytes: usize, at: At) -> Result<(), Error> {
        self.tally.memory = self.tally.memory.saturating_add(bytes);
        let limit = self.limits.max_memory;
        if self.tally.memory > limit {
            return Err(self.error(at, ErrorKind::TooLarge { limit }));
        }
        Ok(())
    }

    /// Adds a cue. One without words is nothing to show, and no damage; one
    /// that is never on the screen, or later than any time, is left out.
    pub(crate) fn add(&mut self, cue: Found, at: At) -> Result<(), Error> {
        /// What is kept of a cue beside its text while pieces are joined, in
        /// lists that have room for twice as many. A file of its own needs
        /// less.
        const CUE: usize = 400;
        if cue.text.is_empty() {
            return Ok(());
        }
        let known = 0..=LATEST;
        let in_order = match (cue.start, cue.end) {
            (Some(start), Some(end)) => start < end,
            _ => true,
        };
        let is_known = |time: Option<i64>| time.is_none_or(|time| known.contains(&time));
        if !in_order || !is_known(cue.start) || !is_known(cue.end) {
            self.leave_out(at);
            return Ok(());
        }
        let limit = self.limits.max_cues;
        if self.tally.cues >= limit {
            return Err(self.error(at, ErrorKind::TooManyCues { limit }));
        }
        self.tally.cues += 1;
        self.take(CUE + cue.text.memory(), at)?;
        self.found.push(cue);
        Ok(())
    }

    /// What was read of a file of its own.
    pub(crate) fn finish(self) -> Subtitles {
        let mut cues: Vec<Cue> = self
            .found
            .into_iter()
            .filter_map(|cue| {
                Some(Cue {
                    start: cue.start?.unsigned_abs(),
                    end: cue.end?.unsigned_abs(),
                    text: cue.text,
                })
            })
            .collect();
        cues.sort_by_key(|cue| cue.start);
        Subtitles {
            track: Track { cues },
            left_out: self.tally.left_out,
            first_left_out: self.tally.first_left_out,
            before_start: 0,
        }
    }
}
