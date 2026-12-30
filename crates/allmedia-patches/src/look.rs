//! When the source was last asked, for all programs that share the folder.
//!
//! Nothing in this crate goes by it: the caller decides when to refresh. This
//! is where it remembers what it has to know for that, also across restarts.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use allmedia_net::shown;
use serde::{Deserialize, Serialize};

use crate::{Content, Error, Fetcher, fetcher::Inner};

/// The last time that a program asked the source for a newer file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    /// When it ended, or when it began if it is not over. To the millisecond.
    pub at: SystemTime,
    /// If not, a program is at it, or was ended in the middle.
    pub is_over: bool,
    /// How many have failed in a row, up to this one.
    pub failures: u32,
    /// For how long after `at` the server wants to be left alone
    /// (`Retry-After`).
    pub leave_alone: Duration,
}

/// The same as it is on the disk.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Noted {
    /// Which source, without the query. What one server says does not count
    /// for another.
    source: String,
    /// In Unix milliseconds.
    at: u64,
    is_over: bool,
    failures: u32,
    /// In milliseconds.
    leave_alone: u64,
}

impl Noted {
    fn new(source: String, look: &Look) -> Self {
        let ms = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        Self {
            source,
            at: ms(look.at.duration_since(UNIX_EPOCH).unwrap_or_default()),
            is_over: look.is_over,
            failures: look.failures,
            leave_alone: ms(look.leave_alone),
        }
    }

    /// `None` if it is about another source, or names no time there can be.
    fn about(self, source: &str) -> Option<Look> {
        (self.source == source).then_some(())?;
        Some(Look {
            at: UNIX_EPOCH.checked_add(Duration::from_millis(self.at))?,
            is_over: self.is_over,
            failures: self.failures,
            leave_alone: Duration::from_millis(self.leave_alone),
        })
    }
}

impl Look {
    /// With what is left of the time that the server had asked for `before`.
    ///
    /// Two programs can ask at the same moment. If one of them is told to
    /// leave the server alone, the other must not wipe that out.
    fn after(mut self, before: Option<Self>) -> Self {
        if let Some(before) = before {
            // Later than this one, if the clock was set back since.
            let passed = self.at.duration_since(before.at).unwrap_or_default();
            let left = before.leave_alone.saturating_sub(passed);
            self.leave_alone = self.leave_alone.max(left);
        }
        self
    }
}

impl<P: Content> Fetcher<P> {
    /// The last look at the source by any program with this folder, as far as
    /// one was kept ([`Fetcher::keep_look`]). `None` as well if the note on it
    /// can't be read, and without a source.
    pub async fn last_look(&self) -> Option<Look> {
        self.on_disk(Inner::last_look).await.ok().flatten()
    }

    /// Tells the other programs, and the next start of this one, of a look.
    /// Returns what is kept: if the server had asked an earlier one for more
    /// time than this one, the rest of that counts here as well.
    pub async fn keep_look(&self, look: Look) -> Result<Look, Error> {
        self.on_disk(move |inner| inner.keep_look(look)).await?
    }
}

impl<P: Content> Inner<P> {
    fn last_look(&self) -> Option<Look> {
        let source = shown(self.config.source.as_ref()?);
        self.cache.read_look()?.about(&source)
    }

    fn keep_look(&self, look: Look) -> Result<Look, Error> {
        let Some(source) = &self.config.source else {
            return Ok(look);
        };
        // Until it is written: another program may have been told something.
        let _hold = self.cache.hold()?;
        let look = look.after(self.last_look());
        self.cache.write_look(&Noted::new(shown(source), &look))?;
        Ok(look)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(60 * 60);

    fn look(at: u32, leave_alone: Duration) -> Look {
        Look {
            at: UNIX_EPOCH + 100 * HOUR + at * HOUR,
            is_over: true,
            failures: 0,
            leave_alone,
        }
    }

    #[test]
    fn what_a_server_wants_outlives_the_next_look() {
        let left = |later: Look, before| later.after(Some(before)).leave_alone;
        let before = look(0, 5 * HOUR);
        assert_eq!(left(look(0, Duration::ZERO), before), 5 * HOUR);
        assert_eq!(left(look(2, Duration::ZERO), before), 3 * HOUR);
        assert_eq!(left(look(2, 9 * HOUR), before), 9 * HOUR);
        assert_eq!(left(look(5, Duration::ZERO), before), Duration::ZERO);
        assert_eq!(left(look(90, Duration::ZERO), before), Duration::ZERO);
        // The clock was set back.
        assert_eq!(left(look(0, Duration::ZERO), look(8, HOUR)), HOUR);
        assert_eq!(look(1, HOUR).after(None), look(1, HOUR));
    }

    #[test]
    fn a_look_comes_back_as_it_was() {
        let source = "https://files.example/p";
        for (at, leave_alone) in [
            (UNIX_EPOCH, Duration::ZERO),
            (UNIX_EPOCH + 9 * HOUR, Duration::from_millis(7)),
        ] {
            let look = Look {
                at,
                is_over: false,
                failures: 3,
                leave_alone,
            };
            let noted = || Noted::new(source.into(), &look);
            assert_eq!(noted().about(source), Some(look));
            assert_eq!(noted().about("https://files.example/other"), None);
        }
        // The longest times there are do no harm.
        let endless = look(0, Duration::MAX);
        let noted = Noted::new(source.into(), &endless).about(source).unwrap();
        assert!(noted.leave_alone > 1_000_000 * HOUR);
        assert_eq!(endless.after(Some(noted)).leave_alone, Duration::MAX);
    }
}
