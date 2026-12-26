//! What a manifest takes in memory while it is read.

use std::sync::Arc;

use crate::Limits;
use crate::error::DashError;

/// What an allocation is rounded up by at most when it is small. So it is also
/// the least one takes, and texts of one letter are mostly this.
pub(crate) const ALLOCATION: usize = 16;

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

    /// Adds to a list. What counts is the room the list gets and not what is
    /// in it: there is some for four with the first one, and later for up to
    /// twice as many as there are.
    pub(crate) fn push<T>(&mut self, list: &mut Vec<T>, item: T) -> Result<(), DashError> {
        if list.len() == list.capacity() {
            let more = list.capacity().max(4);
            self.take(more.saturating_mul(size_of::<T>()))?;
            list.reserve_exact(more);
        }
        list.push(item);
        Ok(())
    }

    /// Copies a text, once there is room for it.
    pub(crate) fn copy(&mut self, text: Option<&str>) -> Result<Option<String>, DashError> {
        let Some(text) = text else {
            return Ok(None);
        };
        self.take(ALLOCATION + text.len())?;
        Ok(Some(text.to_owned()))
    }

    /// The same for a text that several share.
    pub(crate) fn share(&mut self, text: &str) -> Result<Arc<str>, DashError> {
        self.take(2 * ALLOCATION + text.len())?;
        Ok(Arc::from(text))
    }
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
    }

    #[test]
    fn a_list_counts_with_all_the_room_it_has() {
        let limits = Limits {
            max_resolved_bytes: 8 * 12,
            ..Limits::default()
        };
        let mut room = Room::new(&limits, "").unwrap();
        let mut list: Vec<u64> = Vec::new();
        for (number, taken) in [(1, 32), (2, 32), (3, 32), (4, 32), (5, 64), (8, 64)] {
            while list.len() < number {
                assert_eq!(room.push(&mut list, 0), Ok(()));
            }
            assert_eq!(room.taken, taken, "{number}");
            assert_eq!(list.capacity() * 8, taken as usize);
        }
        // Past the limit nothing is made.
        assert!(room.push(&mut list, 0).is_err());
        assert_eq!((list.len(), list.capacity()), (8, 8));
    }

    #[test]
    fn a_copy_counts_before_it_is_made() {
        let limits = Limits {
            max_resolved_bytes: 100,
            ..Limits::default()
        };
        let mut room = Room::new(&limits, "").unwrap();
        assert_eq!(room.copy(None), Ok(None));
        assert_eq!(room.copy(Some("ab")), Ok(Some("ab".to_owned())));
        assert_eq!(room.taken, 18);
        assert_eq!(room.share("ab").as_deref(), Ok("ab"));
        assert_eq!(room.taken, 18 + 34);
        assert!(room.copy(Some(&"x".repeat(40))).is_err());
        assert!(room.share("").is_err());
    }
}
