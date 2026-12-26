//! Links that led to no picture, so that they are not asked again and again.
//!
//! Kept in memory only: after a new start everything may be asked once more.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use crate::{Error, key::Key};

/// So many are remembered at most. Beyond that the ones go that would be
/// forgotten first.
const MOST: usize = 10_000;

/// A picture as somebody asks for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Ask {
    /// Of the whole link, and not the name of the file: a new signature is a
    /// new question.
    pub(crate) link: Key,
    /// Part of the question, because the answer depends on it: a private
    /// address is refused for a public page only.
    pub(crate) page_is_local: bool,
}

/// What an [`Ask`] gets as long as it is remembered: `None` if there is no
/// picture, or the error of the last attempt.
pub(crate) type Refusal = Option<Error>;

#[derive(Debug, Default)]
pub(crate) struct Refusals(HashMap<Ask, (Instant, Refusal)>);

impl Refusals {
    pub(crate) fn add(&mut self, ask: Ask, refusal: Refusal, wait: Duration, now: Instant) {
        // A wait that is too long to be added up is never over.
        let until = now
            .checked_add(wait)
            .unwrap_or_else(|| now + Duration::from_secs(365 * 24 * 60 * 60));
        if self.0.len() >= MOST {
            self.0.retain(|_, (until, _)| *until > now);
        }
        if self.0.len() >= MOST {
            let first = self.0.iter().min_by_key(|(_, (until, _))| *until);
            if let Some(ask) = first.map(|(ask, _)| *ask) {
                self.0.remove(&ask);
            }
        }
        self.0.insert(ask, (until, refusal));
    }

    /// The answer to `ask` that still counts `now`.
    pub(crate) fn get(&mut self, ask: &Ask, now: Instant) -> Option<Refusal> {
        let (until, refusal) = self.0.get(ask)?;
        if *until > now {
            return Some(refusal.clone());
        }
        self.0.remove(ask);
        None
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use allmedia_net::Url;

    use super::*;

    fn ask(n: usize) -> Ask {
        Ask {
            link: Key::of_whole(&Url::parse(&format!("https://i.example/{n}")).unwrap()),
            page_is_local: false,
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn an_answer_counts_until_its_time_is_over() {
        let start = Instant::now();
        let mut refusals = Refusals::default();
        refusals.add(ask(1), None, 5 * MINUTE, start);
        let error = Error::from(io::Error::other("full"));
        refusals.add(ask(2), Some(error), MINUTE, start);

        let almost = start + 5 * MINUTE - Duration::from_millis(1);
        assert!(matches!(refusals.get(&ask(1), almost), Some(None)));
        assert!(refusals.get(&ask(1), start + 5 * MINUTE).is_none());
        // Also when the same moment is asked for again.
        assert!(refusals.get(&ask(1), almost).is_none());

        assert!(matches!(refusals.get(&ask(2), start), Some(Some(_))));
        assert!(refusals.get(&ask(2), start + MINUTE).is_none());
        assert!(refusals.get(&ask(3), start).is_none());
    }

    #[test]
    fn a_public_and_a_local_page_are_told_apart() {
        let now = Instant::now();
        let mut refusals = Refusals::default();
        refusals.add(ask(1), None, MINUTE, now);
        let local = Ask {
            page_is_local: true,
            ..ask(1)
        };
        assert!(refusals.get(&local, now).is_none());
    }

    #[test]
    fn a_wait_without_end_is_no_error() {
        let now = Instant::now();
        let mut refusals = Refusals::default();
        refusals.add(ask(1), None, Duration::MAX, now);
        assert!(refusals.get(&ask(1), now + 1000 * MINUTE).is_some());
    }

    #[test]
    fn only_so_many_are_remembered() {
        let now = Instant::now();
        let mut refusals = Refusals::default();
        for n in 0..MOST {
            refusals.add(ask(n), None, MINUTE * (2 + n as u32), now);
        }
        refusals.add(ask(MOST), None, MINUTE, now);
        assert_eq!(refusals.0.len(), MOST);
        // The one that would have been forgotten first.
        assert!(refusals.get(&ask(0), now).is_none());
        assert!(refusals.get(&ask(1), now).is_some());
        assert!(refusals.get(&ask(MOST), now).is_some());
        // What is over makes room before anything else: the numbers 1 to 998
        // and the one with a single minute.
        refusals.add(ask(MOST + 1), None, MINUTE, now + 1000 * MINUTE);
        assert_eq!(refusals.0.len(), MOST - 999 + 1);
    }
}
