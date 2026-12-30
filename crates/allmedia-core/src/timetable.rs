//! What the user has set to happen by itself: at which times downloads run,
//! in which category each one is, and what follows it.
//!
//! The rules are those of `allmedia_settings`. This module asks them, with a
//! clock and what the core knows of a job, and answers. It changes no job:
//! `actor::timetable` does what follows from the answers.
//!
//! All of it can be turned off ([`crate::CoreConfig::timetable`]). Then
//! downloads run at any time, no job has a category, and nothing follows.

mod categories;
mod clock;
mod command;
mod times;

use std::{
    fmt,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

use allmedia_settings::{Category, Settings, slower};
pub(crate) use categories::category;
pub use categories::category_folder;
pub use clock::{Clock, SystemClock};
pub(crate) use command::run;
pub(crate) use times::Now;

use crate::CoreEvent;

/// Why a queued job does not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scheduled {
    /// When it can, in Unix seconds. `None`: no time is set.
    pub(crate) starts_at: Option<i64>,
}

pub(crate) struct Timetable {
    /// `None`: all of this is turned off.
    clock: Option<Arc<dyn Clock>>,
    settings: Arc<Settings>,
    /// The download folder that the app was given for this run.
    given: Option<PathBuf>,
    now: Now,
    /// Ends when the clock is to be asked again. Only a look replaces it, and
    /// whoever has seen it end takes one.
    pub(crate) alarm: Pin<Box<dyn Future<Output = ()> + Send>>,
    ends: Ends,
}

impl fmt::Debug for Timetable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut f = f.debug_struct("Timetable");
        f.field("clock", &self.clock).field("now", &self.now);
        f.field("ends", &self.ends).finish_non_exhaustive()
    }
}

impl Timetable {
    /// Has taken its first look at the clock, unless that is `None`.
    pub(crate) fn new(
        clock: Option<Arc<dyn Clock>>,
        settings: Arc<Settings>,
        given: Option<PathBuf>,
    ) -> Self {
        let mut timetable = Self {
            clock,
            settings,
            given,
            now: Now::Always,
            alarm: Box::pin(std::future::pending()),
            ends: Ends::default(),
        };
        timetable.look();
        timetable
    }

    /// Whether the user's rules count at all.
    pub(crate) fn is_on(&self) -> bool {
        self.clock.is_some()
    }

    pub(crate) fn settings(&self) -> &Settings {
        &self.settings
    }

    /// After a change. A new schedule counts from the next look on.
    pub(crate) fn set_settings(&mut self, settings: Arc<Settings>) {
        self.settings = settings;
    }

    // ---- times ---------------------------------------------------------------

    /// Asks the clock what counts now, and has the alarm go off when that is
    /// to be done again. Returns whether something else counts than before.
    pub(crate) fn look(&mut self) -> bool {
        let (now, wait) = match &self.clock {
            Some(clock) if self.settings.scheduled => {
                let (now, wait) = times::read(&self.settings.times, &**clock);
                (now, Some(clock.sleep(wait)))
            }
            _ => (Now::Always, None),
        };
        self.alarm = wait.unwrap_or_else(|| Box::pin(std::future::pending()));
        std::mem::replace(&mut self.now, now) != now
    }

    /// Whether this is a time for downloads. Also for whatever else uses the
    /// network by itself, such as seeding.
    pub(crate) fn is_open(&self) -> bool {
        self.scheduled().is_none()
    }

    /// What a job in the queue waits for, if it is not a time for downloads.
    pub(crate) fn scheduled(&self) -> Option<Scheduled> {
        match self.now {
            Now::Always | Now::Open { .. } => None,
            Now::Closed { opens_at } => Some(Scheduled {
                starts_at: opens_at,
            }),
        }
    }

    /// The speed limit that counts now where this one counts at any time.
    /// Both in bytes per second, with 0 for none.
    pub(crate) fn limit(&self, general: u64) -> u64 {
        let of_now = match self.now {
            Now::Open { limit } => limit,
            // What runs all the same was started by the user.
            Now::Always | Now::Closed { .. } => None,
        };
        slower(Some(general).filter(|limit| *limit > 0), of_now).unwrap_or(0)
    }

    // ---- categories ----------------------------------------------------------

    /// The category of a file of this name from these links. `None` is
    /// "Other".
    pub(crate) fn category(&self, name: &str, links: &[&str]) -> Option<&Category> {
        self.clock.as_ref()?;
        category(&self.settings.categories, name, links)
    }

    /// The folder for a file of this name from these links, if it is sorted
    /// in this download folder.
    pub(crate) fn folder(&self, name: &str, links: &[&str], downloads: &Path) -> PathBuf {
        match self.category(name, links) {
            Some(category) => category_folder(category, downloads, self.given.as_deref()),
            None => downloads.to_owned(),
        }
    }

    // ---- what follows ----------------------------------------------------------

    /// The command to run after a download, as it was typed.
    pub(crate) fn then_run(&self) -> Option<String> {
        let typed = self.settings.then_run.trim();
        (self.is_on() && !typed.is_empty()).then(|| typed.to_owned())
    }

    /// The event for a download that has just completed.
    pub(crate) fn finished(&self, id: allmedia_store::JobId, file: PathBuf) -> Option<CoreEvent> {
        self.is_on().then_some(CoreEvent::Finished {
            id,
            file,
            then: self.settings.when_done,
        })
    }

    pub(crate) fn ends(&mut self) -> &mut Ends {
        &mut self.ends
    }

    /// Whether there is news about everything having finished, now that
    /// `is_busy` says whether some download still has something to do.
    pub(crate) fn settle(&mut self, is_busy: bool) -> Option<CoreEvent> {
        let news = self.ends.settle(is_busy)?;
        self.is_on().then(|| match news {
            News::AllFinished => CoreEvent::AllFinished(self.settings.when_all_done),
            News::MoreToDo => CoreEvent::MoreToDo,
        })
    }
}

/// Finds the moment at which everything has finished.
///
/// It comes with the end of a download, good or bad, that leaves nothing to
/// do. When the user pauses or removes the last one, nothing has finished:
/// they are there, and it would be odd if the computer went to sleep for it.
#[derive(Debug, Default)]
pub(crate) struct Ends {
    /// A download has ended since the last [`Ends::settle`].
    has_ended: bool,
    /// The UIs were told that everything has finished.
    is_told: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum News {
    AllFinished,
    MoreToDo,
}

impl Ends {
    /// A download is complete or has failed.
    pub(crate) fn note(&mut self) {
        self.has_ended = true;
    }

    /// Forgets what ended before anybody could hear of it.
    pub(crate) fn forget(&mut self) {
        *self = Self::default();
    }

    fn settle(&mut self, is_busy: bool) -> Option<News> {
        let has_ended = std::mem::take(&mut self.has_ended);
        if is_busy {
            return std::mem::take(&mut self.is_told).then_some(News::MoreToDo);
        }
        let is_news = has_ended && !self.is_told;
        self.is_told |= is_news;
        is_news.then_some(News::AllFinished)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_has_finished_once_until_there_is_more_to_do() {
        let mut ends = Ends::default();
        // The first of two ends, then the other one is paused.
        ends.note();
        assert_eq!(ends.settle(true), None);
        assert_eq!(ends.settle(false), None);
        // It goes on and ends.
        assert_eq!(ends.settle(true), None);
        ends.note();
        assert_eq!(ends.settle(false), Some(News::AllFinished));
        assert_eq!(ends.settle(false), None);
        // One that had been told to stop has ended all the same.
        ends.note();
        assert_eq!(ends.settle(false), None);
        assert_eq!(ends.settle(true), Some(News::MoreToDo));
        assert_eq!(ends.settle(true), None);
        ends.note();
        assert_eq!(ends.settle(false), Some(News::AllFinished));
    }
}
