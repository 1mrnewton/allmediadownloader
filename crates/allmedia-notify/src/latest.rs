//! Things that must not be dropped yet and can't be kept for ever.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// Keeps the `MOST` latest ones.
pub(crate) struct Latest<T, const MOST: usize>(Mutex<VecDeque<Arc<T>>>);

impl<T, const MOST: usize> Latest<T, MOST> {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(VecDeque::new()))
    }

    /// Keeps what `make` gives. Where that is one too many, the oldest one goes
    /// first, before `make` is called.
    pub(crate) fn keep<E>(&self, make: impl FnOnce() -> Result<T, E>) -> Result<Arc<T>, E> {
        while let Some(oldest) = self.one_too_many() {
            drop(oldest);
        }
        let made = Arc::new(make()?);
        self.lock().push_back(Arc::clone(&made));
        Ok(made)
    }

    fn one_too_many(&self) -> Option<Arc<T>> {
        let mut kept = self.lock();
        (kept.len() >= MOST).then(|| kept.pop_front()).flatten()
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<Arc<T>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Writes down when it is made and when it is dropped.
    struct Noted<'a>(u8, &'a RefCell<Vec<String>>);

    impl<'a> Noted<'a> {
        fn new(number: u8, notes: &'a RefCell<Vec<String>>) -> Self {
            notes.borrow_mut().push(format!("made {number}"));
            Self(number, notes)
        }
    }

    impl Drop for Noted<'_> {
        fn drop(&mut self) {
            self.1.borrow_mut().push(format!("dropped {}", self.0));
        }
    }

    #[test]
    fn the_oldest_goes_before_the_next_is_made() {
        let notes = RefCell::default();
        let latest = Latest::<_, 2>::new();
        for number in 1..=4 {
            let made = latest.keep(|| Ok::<_, ()>(Noted::new(number, &notes)));
            assert!(made.is_ok_and(|made| made.0 == number));
        }
        assert_eq!(
            notes.take(),
            [
                "made 1",
                "made 2",
                "dropped 1",
                "made 3",
                "dropped 2",
                "made 4"
            ]
        );
    }

    #[test]
    fn one_that_is_in_use_stays_until_it_is_let_go() {
        let notes = RefCell::default();
        let latest = Latest::<_, 1>::new();
        let first = latest.keep(|| Ok::<_, ()>(Noted::new(1, &notes)));
        assert!(latest.keep(|| Ok::<_, ()>(Noted::new(2, &notes))).is_ok());
        assert_eq!(notes.take(), ["made 1", "made 2"]);
        drop(first);
        assert_eq!(notes.take(), ["dropped 1"]);
    }

    #[test]
    fn nothing_is_kept_of_a_failure() {
        let latest = Latest::<(), 1>::new();
        assert_eq!(latest.keep(|| Err("no server")), Err("no server"));
        assert!(latest.lock().is_empty());
    }
}
