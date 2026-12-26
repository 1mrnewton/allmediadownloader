//! What a manifest takes in memory while it is read.

use crate::Limits;
use crate::error::DashError;

/// What an allocation is rounded up by at most when it is small.
pub(crate) const ALLOCATION: usize = 16;
/// What a text in a list costs beside its letters. The list says where they
/// are, and may have room for twice as many.
const TEXT_BYTES: usize = 2 * size_of::<String>() + ALLOCATION;

/// Counts everything that is kept of a manifest beside its elements and
/// attributes, against [`Limits::max_resolved_bytes`]: the text itself, what
/// is copied out of it, and what the parsed manifest is made of. Those two
/// have limits of their own.
///
/// Nothing is given back. What is kept for a while only is counted as if it
/// stayed, so the count errs upwards.
#[derive(Debug)]
pub(crate) struct Room<'l> {
    pub(crate) limits: &'l Limits,
    taken: u64,
}

impl<'l> Room<'l> {
    /// The room for a manifest with this text.
    ///
    /// # Errors
    ///
    /// Here as below, [`DashError::LinksTooLarge`] when there is none left.
    pub(crate) fn new(limits: &'l Limits, text: &str) -> Result<Self, DashError> {
        let mut room = Self { limits, taken: 0 };
        room.take(text.len())?;
        Ok(room)
    }

    pub(crate) fn take(&mut self, bytes: usize) -> Result<(), DashError> {
        self.taken = self.taken.saturating_add(bytes as u64);
        let limit = self.limits.max_resolved_bytes;
        if self.taken > limit {
            return Err(DashError::LinksTooLarge { limit });
        }
        Ok(())
    }

    /// Takes room for a text of this length that is put together from parts.
    /// One that grows ends up with room for up to twice its length, and is
    /// there twice while it is moved.
    pub(crate) fn grown(&mut self, length: usize) -> Result<(), DashError> {
        self.take(length.saturating_mul(2))
    }
}

/// What these texts take, each in an allocation of its own.
pub(crate) fn texts<'a>(texts: impl IntoIterator<Item = &'a String>) -> usize {
    let texts = texts.into_iter();
    texts.map(|text| TEXT_BYTES + text.len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_counts_against_one_limit() {
        let limits = Limits {
            max_resolved_bytes: 100,
            ..Limits::default()
        };
        let full = Err(DashError::LinksTooLarge { limit: 100 });
        let mut room = Room::new(&limits, &"x".repeat(60)).unwrap();
        assert_eq!(room.take(20), Ok(()));
        assert_eq!(room.grown(10), Ok(()));
        assert_eq!(room.take(1), full);
        assert_eq!(room.take(usize::MAX), full);
        assert_eq!(room.grown(usize::MAX), full);
        assert!(Room::new(&limits, &"x".repeat(101)).is_err());
        let two = ["ab".to_owned(), String::new()];
        assert_eq!(texts(&two), 2 * TEXT_BYTES + 2);
    }
}
