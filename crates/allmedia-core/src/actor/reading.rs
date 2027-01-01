//! Reading what is behind a link, before there is a place for the download.
//!
//! What a job is, and whether its user has something to choose, is known only
//! once its link was looked at. That look needs no place in a queue: the user
//! is asked, and sees the name and the size, while other downloads take all of
//! them.
//!
//! - Reading is a run like any other, with `Run::is_reading` set, and stays
//!   in `Phase::Probing`. So whatever ends such a run ends this one: a
//!   pause, a removal, a shutdown, the end of the time for downloads.
//! - It ends where the file would get its place. Nothing is written, and no
//!   more is asked of the server than what tells name and size.
//! - [`AT_ONCE`] jobs are read at a time, of all queues together, in the order
//!   of the list. It counts for no queue, and that a queue is stopped is
//!   nothing to it.
//! - A job that was read waits in its queue with what was found ([`Ready`]),
//!   and its download begins there. After [`GOOD_FOR`] that is too old: links
//!   in a page are signed for a while only. Then the run that has the place
//!   reads the page again, as it does for a job whose user has chosen, and for
//!   one that was read before the app was started. That does not count here.
//!   It does so too if the user has handed over cookies since, or removed some:
//!   those of then are in every request that was found.
//! - A torrent is not read: what its magnet link leads to is found by the
//!   torrent's own run.

use allmedia_engine::SourceRequest;
use allmedia_store::{JobId, JobState};
use tracing::debug;

use super::{Actor, Entry, save::Part, timetable::sort};
use crate::{
    cookies::{Cookies, Sent},
    list::Item,
    media::{Download, Media, Plan},
    naming::first_good,
    queues::Queues,
    task::Told,
    timetable::Timetable,
};

/// How many jobs are read at the same time.
pub(super) const AT_ONCE: usize = 3;

/// For how long a download can begin with what was read, in seconds.
const GOOD_FOR: i64 = 10 * 60;

/// What a run that only reads has found for the run that downloads.
pub(crate) struct Ready {
    /// What the run goes for. It is not always the link that the job was added
    /// with: that one can have been caught on a page.
    pub(crate) link: SourceRequest,
    pub(crate) sent: Sent,
    /// Its backends are those of then. The download is made with the ones
    /// there are when it begins.
    pub(crate) media: Media,
    pub(crate) item: Option<Item>,
    pub(crate) goal: Goal,
    /// What is known of its links, for a download that begins at once. Later
    /// their servers are asked again.
    pub(crate) told: Told,
}

/// What a job has to download.
pub(crate) struct Goal {
    pub(crate) download: Download,
    /// How its links are found again, if they are from a page.
    pub(crate) again: Option<Plan>,
    /// The look at the job's link has asked for this very file, and got it.
    pub(crate) is_seen: bool,
}

/// [`Ready`], and when that was.
pub(super) struct Kept {
    pub(super) ready: Box<Ready>,
    /// In Unix seconds.
    at: i64,
    /// It was this moment: nobody has been told that the job has waited.
    pub(super) is_new: bool,
}

impl Kept {
    fn is_good(&self, now: i64, cookies: &Cookies) -> bool {
        // A clock that was set back says nothing about its age.
        (0..=GOOD_FOR).contains(&(now - self.at)) && cookies.are_still(&self.ready.sent)
    }
}

impl Entry {
    /// Its link is being looked at, which takes no place.
    pub(super) fn is_reading(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.is_reading)
    }

    /// Whether its link has to be looked at before it can be next in its
    /// queue: nobody has done that yet, or there is something to ask its user
    /// that was not to be asked then.
    pub(super) fn is_to_read(&self, timetable: &Timetable) -> bool {
        let meta = &self.meta;
        if meta.torrent.is_some() || self.rec.dest.is_some() {
            return false;
        }
        // Who has chosen a format has seen the page. What was chosen of a list
        // are places in it, and what stands there is for the page to say.
        let is_chosen = meta.chosen && meta.items.is_none();
        let was_read = meta.found_name.is_some() || is_chosen;
        !was_read || self.is_to_ask(timetable)
    }

    /// It is read in a queue that is stopped, and will wait there.
    pub(super) fn only_reads(&self, queues: &Queues) -> bool {
        self.removing.is_none() && self.is_reading() && queues.holds(self)
    }

    /// Its link was looked at, and there was nothing to ask about it. `name` is
    /// what its file will be called.
    pub(super) fn was_looked_at(&mut self, name: String) {
        self.meta.looked_for = Some(self.asked);
        self.meta.found_name = Some(name);
    }

    /// Its link is another one now, of which nothing is known.
    pub(super) fn forget_what_was_read(&mut self) {
        self.ready = None;
        self.meta.looked_for = None;
        self.meta.found_name = None;
    }
}

impl Actor {
    /// Whether a job would be read now if its turn had come.
    pub(super) fn may_be_read(&self, entry: &Entry) -> bool {
        entry.is_waiting()
            && entry.run.is_none()
            && entry.is_to_read(&self.timetable)
            && entry.scheduled(&self.timetable).is_none()
    }

    /// Reads what is to be read, as far as there is room for that. Those that
    /// the user has started by hand come first.
    pub(super) async fn read_what_is_new(&mut self) {
        let reading = self.jobs.values().filter(|e| e.is_reading()).count();
        let mut room = AT_ONCE.saturating_sub(reading);
        for by_hand in [true, false] {
            if room == 0 {
                return;
            }
            for id in self.order.clone() {
                let is_next = |e: &Entry| e.meta.start_now == by_hand && self.may_be_read(e);
                if !self.jobs.get(&id).is_some_and(is_next) {
                    continue;
                }
                self.start(id, true).await;
                // One that could not even be started has failed.
                room -= usize::from(self.jobs.get(&id).is_some_and(Entry::is_reading));
                if room == 0 {
                    return;
                }
            }
        }
    }

    /// Whether a job that is being read will want a place of its queue in a
    /// moment. Whoever comes after it in the list leaves that place to it, or
    /// the order would be that in which the sites answer.
    pub(super) fn will_want_a_place(&self, entry: &Entry) -> bool {
        let is_early = !self.timetable.is_open() && !entry.meta.is_free_of_times();
        entry.is_reading() && !self.queues.holds(entry) && !is_early
    }

    /// What was read for a job whose turn has come, if it is still good.
    pub(super) fn take_ready(&mut self, id: JobId) -> Option<Kept> {
        let now = self.config.clock.now();
        let kept = self.jobs.get_mut(&id)?.ready.take()?;
        kept.is_good(now, &self.cookies).then_some(kept)
    }

    /// A job has been read, and there is nothing to ask its user. It waits for
    /// a place with what was found, or has one right now.
    pub(super) async fn has_read(
        &mut self,
        id: JobId,
        names: Vec<String>,
        total: Option<u64>,
        ready: Box<Ready>,
    ) {
        if total.is_some() && self.was_answered(id) {
            self.has_answered(id);
        }
        let at = self.config.clock.now();
        // With a list of thousands of items most of it is never used.
        for entry in self.jobs.values_mut() {
            let is_old = |kept: &mut Kept| !kept.is_good(at, &self.cookies);
            entry.ready.take_if(is_old);
        }
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let own = entry.rec.filename.clone();
        let name = first_good(own.into_iter().chain(names));
        // The leave to replace a file was for the other folder.
        entry.replace &= !sort(&self.timetable, &entry.meta, &mut entry.rec, &name);
        entry.was_looked_at(name);
        entry.rec.total = total.or(entry.rec.total);
        entry.ready = Some(Kept {
            ready,
            at,
            is_new: true,
        });
        entry.run = None;
        // Nobody is told of it, or has to save it, if it goes on right now.
        let before = std::mem::replace(&mut entry.rec.state, JobState::Queued);
        self.schedule().await;
        let waits = (self.jobs.get_mut(&id)).filter(|e| e.is_waiting() && e.run.is_none());
        if let Some(entry) = waits {
            entry.rec.state = before;
            if let Some(kept) = &mut entry.ready {
                // The server may have another file by then, or send elsewhere
                // for it.
                kept.is_new = false;
                kept.ready.told = Told::Before;
                kept.ready.goal.is_seen = false;
            }
            debug!(%id, "read, and waits for its turn");
            self.save(id, Part::Progress).await;
            self.save_meta(id).await;
            self.set_state(id, JobState::Queued).await;
        }
        self.check_shutdown().await;
    }
}

#[cfg(test)]
impl Actor {
    /// Nobody looks at the link of this job any more: it waits for its place.
    pub(super) async fn is_read(&mut self, id: JobId) {
        if let Some(entry) = self.jobs.get_mut(&id) {
            if let Some(run) = entry.run.take() {
                run.task.abort();
            }
            entry.was_looked_at("file.bin".into());
        }
        self.set_state(id, JobState::Queued).await;
    }
}
