//! What follows from the user's schedule, categories and wishes for after a
//! download. `crate::timetable` knows what they say; this does it.
//!
//! - A job that waits for its time is `Queued` like any other, and `schedule`
//!   passes over it. A download whose time is over is paused, and `finished`
//!   puts it back in the queue because no user has asked for the pause. So a
//!   job the user paused is never touched here.
//! - The page of a job that is to ask its user something is read at any time.
//!   They are asked while they are there, and not in the middle of the night
//!   with nothing downloaded in the morning. No byte of a file is saved
//!   before its time (`put_back`).
//! - A torrent neither downloads nor sends outside of the times. What becomes
//!   of it is with the rest about torrents (`hold_torrent`).
//! - A folder is only a guess until the job's file is about to be made
//!   (`assign_dest`). The user's own choice has no `sort_in` and stays.

use std::path::{Path, PathBuf};

use allmedia_settings::{AskQuality, Category, Field, Settings};
use allmedia_store::{JobId, JobRecord, JobState};

use super::{Actor, Entry, Phase, expand::News};
use crate::{
    CoreError,
    caught::{likely_name, page_link},
    meta::JobMeta,
    naming::name_from_url,
    queues::Queues,
    timetable::{Scheduled, Timetable, category, run},
};

impl Entry {
    /// For which links the user chooses, if its is one of them. `as_set` is
    /// the user's setting for it.
    pub(super) fn question(&self, as_set: AskQuality) -> AskQuality {
        // A job that has a file already is past the question.
        match &self.meta {
            _ if self.rec.dest.is_some() => AskQuality::Never,
            meta if meta.ask => AskQuality::Always,
            meta if meta.ask_as_set => as_set,
            _ => AskQuality::Never,
        }
    }

    /// Whether its page is to be read for a question to the user.
    pub(super) fn is_to_ask(&self, timetable: &Timetable) -> bool {
        let is_answered = |question| self.meta.looked_for == Some(question);
        match self.question(timetable.settings().ask_quality) {
            AskQuality::Never => false,
            // Who asks about every link has asked about the lists.
            AskQuality::Playlists if is_answered(AskQuality::Always) => false,
            question => !is_answered(question),
        }
    }

    /// What keeps it in the queue, or a complete torrent from sending, if that
    /// is the time of day.
    pub(super) fn scheduled(&self, timetable: &Timetable) -> Option<Scheduled> {
        let waits = self.is_waiting() || self.is_seeding();
        let is_free = !waits || self.meta.is_free_of_times() || self.is_to_ask(timetable);
        timetable.scheduled().filter(|_| !is_free)
    }

    /// Its category as the user's rules are now.
    pub(super) fn category<'a>(&self, timetable: &'a Timetable) -> Option<&'a Category> {
        let name = expected_name(&self.rec, &self.meta);
        let links = links_of(&self.rec, &self.meta);
        timetable.sorting().category(&name, &links)
    }

    /// Whether it still has something to do. One that waits for the network
    /// has: it goes on by itself. One that waits in a stopped queue has not: it
    /// is like one that the user has paused.
    pub(super) fn is_busy(&self, queues: &Queues) -> bool {
        let waits = || self.is_waiting() || self.awaits_choice() || self.waits_for_network();
        self.removing.is_none() && (self.goes_on() || waits() && !queues.holds(self))
    }
}

/// The name of the job's file, if one was given or found.
pub(super) fn known_name<'a>(rec: &'a JobRecord, meta: &'a JobMeta) -> Option<&'a str> {
    rec.filename.as_deref().or(meta.found_name.as_deref())
}

/// The name of the job's file, or as much of it as is known: enough to tell
/// what it is.
pub(super) fn expected_name(rec: &JobRecord, meta: &JobMeta) -> String {
    if let Some(name) = known_name(rec, meta) {
        return name.to_owned();
    }
    // `1080p mp4`: the page has been read, and the format chosen.
    let format = meta.format.as_ref().and_then(|format| {
        let label = format.label.split(',').next()?;
        label.split_whitespace().last()
    });
    match format {
        Some(ext) => format!("media.{ext}"),
        None => likely_name(rec, meta).unwrap_or_else(|| name_from_url(&rec.url)),
    }
}

/// The links that tell what site the job is from: its own, and that of the
/// page it was caught on.
pub(super) fn links_of<'a>(rec: &'a JobRecord, meta: &'a JobMeta) -> Vec<&'a str> {
    let page = page_link(meta);
    page.into_iter().chain([rec.url.as_str()]).collect()
}

/// Puts a job without a file into the folder of its category, now that its
/// file is thought to have this name. Returns whether that is another one
/// than before. A job whose folder was chosen by the user stays there.
pub(super) fn sort(timetable: &Timetable, meta: &JobMeta, rec: &mut JobRecord, name: &str) -> bool {
    let Some(downloads) = meta.sort_in.as_deref().filter(|_| rec.dest.is_none()) else {
        return false;
    };
    let folder = timetable
        .sorting()
        .folder(name, &links_of(rec, meta), downloads);
    let is_new = folder != rec.dir;
    rec.dir = folder;
    is_new
}

/// Puts a job of an earlier run into its folder for this one.
///
/// One that was stopped before its first byte has a place still, with nothing
/// there. A folder that was given for this run counts for it as for one that
/// has never started. The place is only left in memory: it counts again in the
/// next run, unless the job has got another one by then.
pub(super) fn sort_at_start(timetable: &Timetable, entry: &mut Entry) {
    let is_outside = |place: &PathBuf| timetable.sorting().is_outside(place);
    if entry.meta.sort_in.is_some()
        && entry.rec.dest.as_ref().is_some_and(is_outside)
        && !entry.has_begun()
    {
        entry.rec.dest = None;
        // The number it has there says nothing about another folder.
        let wanted = entry.meta.wanted_name.clone();
        entry.rec.filename = wanted.or(entry.rec.filename.take());
        entry.rec.resume = None;
        entry.read_saved();
    }
    let name = expected_name(&entry.rec, &entry.meta);
    sort(timetable, &entry.meta, &mut entry.rec, &name);
}

/// What goes into a new job's `sort_in` when the user has named no folder.
pub(super) fn sort_in(timetable: &Timetable, downloads: &Path) -> Option<PathBuf> {
    // It is saved as text. A path that is none is left out of this.
    let can_be_saved = downloads.to_str().is_some();
    (timetable.is_on() && can_be_saved).then(|| downloads.to_owned())
}

impl Actor {
    // ---- times -----------------------------------------------------------------

    /// Asks the clock what counts now, and does what follows from it.
    pub(super) async fn look_at_the_clock(&mut self) {
        let is_new = self.timetable.look();
        self.set_limit();
        if is_new {
            // Told on the next progress tick: what waits, and until when.
            self.queue_moved = true;
        }
        if !self.timetable.is_open() {
            self.hold().await;
        } else if is_new {
            self.send_again().await;
        }
        if is_new {
            self.schedule().await;
        }
    }

    /// The speed limit in force: the general one, or that of the time if it
    /// is less.
    pub(super) fn set_limit(&self) {
        let limit = self.timetable.limit(self.preferences.speed_limit());
        self.engine.global_limit().set_rate(limit);
    }

    /// Stops what runs outside of the times, with its progress.
    async fn hold(&mut self) {
        for id in self.order.clone() {
            if !self.is_out_of_time(id) || self.hold_torrent(id) {
                continue;
            }
            let Some(entry) = self.jobs.get_mut(&id) else {
                continue;
            };
            let asks = entry.is_to_ask(&self.timetable);
            let Some(run) = entry.run.as_mut().filter(|run| !run.pause_requested) else {
                continue;
            };
            match &run.phase {
                Phase::Probing if asks => {}
                Phase::Probing => {
                    run.task.abort();
                    entry.run = None;
                    self.set_state(id, JobState::Queued).await;
                }
                // It is stopped as soon as it can be: see `Internal::Started`.
                Phase::Starting => {}
                // Everything has been downloaded.
                Phase::Downloading(control) if control.is_finishing() => {}
                Phase::Downloading(control) => control.pause(),
            }
        }
    }

    /// Whether this is not the time for the download of this job.
    pub(super) fn is_out_of_time(&self, id: JobId) -> bool {
        let is_free = |entry: &Entry| entry.meta.is_free_of_times();
        !self.timetable.is_open() && !self.jobs.get(&id).is_some_and(is_free)
    }

    /// Everything about a job was found out before its time, `name` for its
    /// file too. It waits in the queue with that, and is not looked at again
    /// until it can start.
    pub(super) async fn put_back(&mut self, id: JobId, name: String) {
        if let Some(entry) = self.jobs.get_mut(&id) {
            entry.run = None;
            entry.was_looked_at(name);
        }
        self.save_meta(id).await;
        self.set_state(id, JobState::Queued).await;
        self.schedule().await;
        self.check_shutdown().await;
    }

    /// Starts a job whatever the time is, however many run, and also if its
    /// queue is stopped. The caller calls `schedule()`.
    pub(super) async fn start_now(&mut self, id: JobId) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        let is_stopping = entry.is_stopping();
        let goes_on = entry.is_waiting() || (entry.run.is_some() && !is_stopping);
        let before = std::mem::replace(&mut entry.meta.start_now, true);
        if !goes_on && let Err(e) = self.resume(id).await {
            self.visible_mut(id)?.meta.start_now = before;
            return Err(e);
        }
        self.save_meta(id).await;
        self.announce(id);
        self.look_for_network_of(id);
        Ok(())
    }

    /// The user has paused the job, and with that taken back that they had
    /// started it, or its list, outside of the times. Nor does it go on by
    /// itself any more in a stopped queue.
    pub(super) async fn forget_start_now(&mut self, id: JobId) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.is_to_end = false;
        if entry.meta.is_free_of_times() {
            entry.meta.start_now = false;
            entry.meta.any_time = false;
            self.save_meta(id).await;
        }
    }

    // ---- when the rules change -------------------------------------------------

    /// Makes a change of the settings count. `before` is how they were.
    pub(super) async fn rules_changed(&mut self, field: Field, before: &Settings) {
        self.timetable
            .set_settings(self.preferences.saved().clone());
        match field {
            Field::Scheduled | Field::Times => self.look_at_the_clock().await,
            Field::LimitDownload => self.set_limit(),
            Field::Categories => {
                self.sort_again(before);
                // One that waits for a choice can belong to another disk now.
                self.row_facts.disks.look_soon();
            }
            // Others may have a page to read before their time, also some that
            // were looked at with less to ask.
            Field::AskQuality => self.schedule().await,
            // Read where they are used, or not used here.
            _ => {}
        }
    }

    /// Jobs without a file go to the folders of the new categories. A file
    /// that is there, or was begun, stays where it is; only the category it
    /// is shown in can be another one.
    fn sort_again(&mut self, before: &Settings) {
        if !self.timetable.is_on() {
            return;
        }
        for id in &self.order {
            let Some(entry) = self.jobs.get_mut(id) else {
                continue;
            };
            let name = expected_name(&entry.rec, &entry.meta);
            let links = links_of(&entry.rec, &entry.meta);
            let was = category(&before.categories, &name, &links);
            let is = self.timetable.sorting().category(&name, &links);
            let is_another = was.map(|one| &one.name) != is.map(|one| &one.name);
            let is_moved = sort(&self.timetable, &entry.meta, &mut entry.rec, &name);
            // The leave to replace a file was for the other folder.
            entry.replace &= !is_moved;
            if is_moved || is_another {
                self.news.push_back(News::Changed(*id));
            }
        }
    }

    // ---- what follows ----------------------------------------------------------

    /// A download has completed a moment ago.
    pub(super) async fn follow(&mut self, id: JobId) {
        let Some(file) = self.jobs.get(&id).and_then(|entry| entry.rec.dest.clone()) else {
            return;
        };
        if let Some(event) = self.timetable.finished(id, file.clone()) {
            self.emit(event);
        }
        if let Some(command) = self.timetable.then_run() {
            run(&command, &file).await;
        }
    }

    /// Tells the UIs if everything has finished with what happened last, or
    /// if there is more to do again.
    pub(super) fn settle(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let (mut is_busy, mut reads) = (false, false);
        for entry in self.jobs.values() {
            match entry.only_reads(&self.queues) {
                true => reads = true,
                false => is_busy |= entry.is_busy(&self.queues),
            }
        }
        if reads && !is_busy {
            // Once that is over there is nothing more to do, or there is.
            return;
        }
        if let Some(event) = self.timetable.settle(is_busy) {
            self.emit(event);
        }
    }

    /// A new link, whether or not it starts right away.
    pub(super) fn note_more_to_do(&mut self) {
        if let Some(event) = self.timetable.settle(true) {
            self.emit(event);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicI64, Ordering},
        },
        time::Duration,
    };

    use allmedia_settings::{Change, Days, Limit, Slot, Time};
    use tokio::sync::broadcast;

    use super::*;
    use crate::{Clock, CoreConfig};

    /// Shows UTC, and never wakes anybody: the test looks by itself.
    #[derive(Debug, Default)]
    struct Shown(AtomicI64);

    impl Clock for Shown {
        fn now(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
        fn offset(&self, _: i64) -> i32 {
            0
        }
        fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test]
    async fn the_smaller_of_the_two_limits_is_in_force_after_every_change() {
        const KB: u64 = 1024;
        let clock = Arc::new(Shown::default());
        let mut config = CoreConfig::new(std::env::temp_dir().join("amd-never-written"));
        config.clock = clock.clone();
        let mut actor = Actor::load(config, broadcast::channel(16).0).await.unwrap();
        let slot = |start, stop, limit| Slot {
            days: Days::EVERY,
            start: Time::parse(start).unwrap(),
            stop: Time::parse(stop).unwrap(),
            limit,
        };
        let general = |on, kbs| Change::LimitDownload(Limit { on, kbs });
        let rows = vec![
            slot("01:00", "02:00", Some(500)),
            slot("02:00", "03:00", Some(2000)),
            slot("03:00", "04:00", None),
        ];
        let at = |hour: i64| (Some(hour), None);
        let set = |change| (None, Some(change));
        // Either the clock shows another hour, or a setting is changed.
        for (step, ((hour, change), limit)) in [
            // No schedule yet, and no limit.
            (at(1), 0),
            (set(general(true, 900)), 900),
            (set(Change::Times(rows)), 900),
            (set(Change::Scheduled(true)), 500),
            (at(2), 900),
            (at(3), 900),
            // Outside of the times it is for what was started by hand.
            (at(5), 900),
            (set(general(false, 900)), 0),
            (at(1), 500),
            (at(2), 2000),
            (at(3), 0),
            (set(general(true, 3000)), 3000),
            (at(2), 2000),
            (set(general(true, 1000)), 1000),
            (set(general(true, 2000)), 2000),
            (set(Change::Scheduled(false)), 2000),
            (at(1), 2000),
            (set(Change::Scheduled(true)), 500),
            (
                set(Change::Times(vec![slot("01:00", "02:00", Some(100))])),
                100,
            ),
            (set(Change::Times(vec![])), 2000),
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(hour) = hour {
                clock.0.store(hour * 60 * 60, Ordering::SeqCst);
                actor.look_at_the_clock().await;
            }
            if let Some(change) = change {
                actor.change_setting(change).await.unwrap();
            }
            let in_force = actor.engine.global_limit().rate();
            assert_eq!(in_force, limit * KB, "step {step}");
        }
    }

    #[test]
    fn a_job_is_named_by_what_is_known_of_it() {
        let expected = |link: &str, name: Option<&str>, label: Option<&str>| {
            let mut rec = JobRecord::new(link, "/");
            rec.filename = name.map(str::to_owned);
            let format = label.map(|label| crate::FormatPick {
                ids: vec![],
                label: label.into(),
            });
            let meta = JobMeta {
                format,
                ..JobMeta::default()
            };
            expected_name(&rec, &meta)
        };
        let page = "https://a.example/watch/file.html";
        assert_eq!(expected(page, None, None), "file.html");
        for (label, name) in [
            ("1080p mp4", "media.mp4"),
            ("1080p webm, no sound", "media.webm"),
            ("audio m4a", "media.m4a"),
            ("", "file.html"),
        ] {
            assert_eq!(expected(page, None, Some(label)), name);
        }
        assert_eq!(expected(page, Some("a.zip"), Some("720p mp4")), "a.zip");

        // What was found before its time, unless the user has given a name.
        let mut rec = JobRecord::new(page, "/");
        let meta = JobMeta {
            found_name: Some("song.mp3".into()),
            ..JobMeta::default()
        };
        assert_eq!(expected_name(&rec, &meta), "song.mp3");
        rec.filename = Some("a.zip".into());
        assert_eq!(expected_name(&rec, &meta), "a.zip");
    }
}
