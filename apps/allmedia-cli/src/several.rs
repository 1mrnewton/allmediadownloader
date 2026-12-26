//! `amd get --items`: some of the items of a list, one after the other.
//!
//! They are jobs of one core with one database, so the same command goes on
//! after a pause. The core knows its jobs and not which item each one is; a
//! note beside the database keeps that ([`Note`]), together with the options
//! that they were added with.
//!
//! An item can be a list itself. The core puts the jobs for what is in it in
//! the place of the item's, and all of them count as that item.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    io::ErrorKind,
    path::Path,
    time::Duration,
};

use allmedia_core::{
    Choice, CoreError, CoreEvent, Inspection, JobId, JobProgress, JobState, JobView,
};
use tokio::time::{Instant, timeout_at};

use crate::{
    dest::{Dest, options_key},
    failure::{self, Failed, Left},
    get::{Command, End, downloading, folder_is_gone, no_sound, of_total, started_over},
    items::Items,
    log,
    session::{Answer, Next, Session},
    stop::Stop,
    ui,
    wait::{Look, Meter},
};

/// How long Ctrl-C waits for the core to tell of new jobs. It does so several
/// times a second.
const LAST_WORDS: Duration = Duration::from_secs(1);

/// The name of the note.
const NOTE: &str = "items";

/// One download of the command.
struct Row {
    /// The number of its item in the list, from 1.
    item: usize,
    job: JobView,
    /// The bytes that the last run saved, until it is clear what became of
    /// them.
    saved: Option<u64>,
    /// There were bytes at some time, now or in an earlier run.
    had_data: bool,
    /// That it is being downloaded has been said.
    told: bool,
}

impl Row {
    fn new(item: usize, job: JobView) -> Self {
        let saved = failure::saved(&job);
        Self {
            item,
            job,
            saved: None,
            had_data: saved > 0,
            told: false,
        }
    }

    /// Something was written for it, in this run or an earlier one. The
    /// folder to save into was there then.
    fn has_begun(&self) -> bool {
        self.told || self.had_data || self.job.state == JobState::Completed
    }
}

pub(crate) struct Several<'a, 'f> {
    command: &'a Command,
    items: &'a Items,
    session: &'a mut Session<'f>,
    meter: Meter,
    /// How many items the list has. 0: not known yet.
    count: usize,
    /// In the order of the core, which downloads them in it.
    rows: Vec<Row>,
    /// That a format has no sound is said once.
    told_no_sound: bool,
    /// The job of the list itself, until the core has told that it is gone.
    /// That comes after its word about each of the jobs in its place.
    list: Option<JobId>,
}

impl<'a, 'f> Several<'a, 'f> {
    pub(crate) fn new(
        command: &'a Command,
        items: &'a Items,
        session: &'a mut Session<'f>,
    ) -> Self {
        Self {
            command,
            items,
            session,
            meter: Meter::new(command.limit()),
            count: 0,
            rows: Vec::new(),
            told_no_sound: false,
            list: None,
        }
    }

    pub(crate) async fn drive(mut self) -> Answer<End> {
        // 0 is written too: the database remembers the last run's limit.
        let limit = self.command.limit();
        self.session.core.set_speed_limit(limit).await?;
        if let Some(end) = self.load().await? {
            return Ok(end);
        }
        let missing = self.missing();
        if missing.as_ref().is_none_or(|missing| !missing.is_empty())
            && let Some(end) = self.choose().await?
        {
            return Ok(end);
        }
        // Without the note a later run would download everything again.
        if let Err(e) = self.save() {
            return Ok(End::Kept(Err(e)));
        }
        for row in &self.rows {
            if row.job.state.can_resume() {
                self.session.core.resume(row.job.id).await?;
            }
        }
        // One that failed last time has not failed now.
        self.sync().await?;
        self.follow().await
    }

    /// Takes over what the last run of this command left. Returns how the
    /// command ends if that is out of reach.
    async fn load(&mut self) -> Answer<Option<End>> {
        let jobs = self.session.core.list().await?;
        let note = std::fs::read_to_string(self.command.record.note(NOTE));
        let note = note.ok().and_then(|note| Note::read(&note));
        let Some(note) = note else {
            self.forget(jobs.iter().map(|job| job.id)).await?;
            return Ok(None);
        };
        // Before anything is forgotten.
        if let Some(stop) = failure::finished_away(&jobs, self.command.dest.folder()) {
            return Ok(Some(End::Kept(Err(stop))));
        }
        let options = Options::of(self.command);
        let had_progress = jobs.iter().any(|job| failure::saved(job) > 0);
        if note.options.format != options.format {
            if had_progress {
                self.session.say(
                    "The last run used another format, so all items are downloaded again. \
                     Its finished files stay.",
                );
            }
            self.forget(jobs.iter().map(|job| job.id)).await?;
            return Ok(None);
        }
        let same_headers = note.options.headers == options.headers;
        let items = items_of(&note.rows, &jobs);
        // What came of an item that was itself a list belongs together: to
        // get one of its files again, the whole of it has to be chosen again.
        let mut gone = HashSet::new();
        for (job, item) in jobs.iter().zip(&items) {
            let is_good = match job.state {
                JobState::Completed => job.dest.as_ref().is_some_and(|file| !is_gone(file)),
                _ => same_headers && !job.details.awaiting_choice,
            };
            if !is_good {
                gone.extend(*item);
            }
        }
        if !same_headers
            && jobs
                .iter()
                .any(|j| j.state != JobState::Completed && failure::saved(j) > 0)
        {
            self.session
                .say("The last run used other headers; its partial downloads are replaced.");
        }
        self.count = note.count;
        let mut useless = Vec::new();
        for (job, item) in jobs.into_iter().zip(items) {
            match item.filter(|item| !gone.contains(item)) {
                Some(item) => {
                    let mut row = Row::new(item, job);
                    row.saved = row.had_data.then(|| failure::saved(&row.job));
                    self.rows.push(row);
                }
                None => useless.push(job.id),
            }
        }
        let finished = self.items_where(|row| row.job.state == JobState::Completed);
        if !self.rows.is_empty() {
            self.session.say(format_args!(
                "Going on with the last run, which has saved {} of {}.",
                finished.len(),
                items_in_words(self.items.numbers(self.count).map_or(0, |n| n.len()))
            ));
        }
        self.forget(useless).await?;
        Ok(None)
    }

    /// Takes jobs off the core's list, and the partial files with them.
    async fn forget(&mut self, jobs: impl IntoIterator<Item = JobId>) -> Answer<()> {
        for id in jobs {
            self.session.core.remove(id, false).await?;
        }
        Ok(())
    }

    /// The items that are asked for and have no job. `None`: the list has to
    /// be looked at to know them.
    fn missing(&self) -> Option<Vec<usize>> {
        let mut missing = self.items.numbers(self.count).ok()?;
        if self.count == 0 {
            return None;
        }
        let there: HashSet<usize> = self.rows.iter().map(|row| row.item).collect();
        missing.retain(|item| !there.contains(item));
        Some(missing)
    }

    /// Looks at the link and adds a job for each item that has none. Returns
    /// how the command ends if there is nothing to go on with.
    async fn choose(&mut self) -> Answer<Option<End>> {
        if let Err(e) = self.command.dest.check_free() {
            return Ok(Some(self.end(Err(Stop::failed(e)))));
        }
        // If this run ends before the choice is made, the job for the list
        // stays in the database. The next run must not take it for an item
        // that the note names and that has no job any more.
        if let Err(e) = self.save() {
            return Ok(Some(self.end(Err(e))));
        }
        let mut request = self.command.request();
        request.ask = true;
        let root = self.session.core.add(request).await?;
        let mut job = self.session.find(root).await?;
        while !job.details.awaiting_choice {
            match &job.state {
                JobState::Failed { reason } => {
                    let folder = self.command.dest.folder();
                    let stop = failure::explain(&job, reason, false, folder, None).stop;
                    self.forget([root]).await?;
                    return Ok(Some(self.end(Err(stop))));
                }
                // A file, of which there is nothing to choose.
                JobState::Downloading | JobState::Finalizing | JobState::Completed => {
                    return self.only(job).await;
                }
                _ => {}
            }
            match self.session.next(true).await? {
                Next::Interrupted => {
                    self.session.pause().await;
                    self.session.say("Cancelled before the download started.");
                    return Ok(Some(self.end(Err(Stop::Interrupted))));
                }
                Next::Lagged => job = self.session.find(root).await?,
                Next::Event(CoreEvent::Added(v) | CoreEvent::Changed(v)) if v.id == root => job = v,
                Next::Event(_) => {}
            }
        }
        let count = match self.session.core.choices(root).await? {
            Inspection::Playlist(list) => list.entries.len(),
            _ => return self.only(job).await,
        };
        // Says what is wrong with the numbers, if something is.
        if let Err(why) = self.items.numbers(count) {
            return self.refuse(root, why).await;
        }
        self.counted(count).await?;
        let missing = self.missing().unwrap_or_default();
        let choice = Choice::Items {
            items: missing.iter().map(|item| item - 1).collect(),
            // The one of the command.
            selector: None,
        };
        match self.session.core.choose(root, choice).await {
            Ok(()) => {}
            Err(CoreError::InvalidItems(why)) => return self.refuse(root, why).await,
            Err(e) => return Err(e),
        }
        self.list = Some(root);
        let known: HashSet<JobId> = self.rows.iter().map(|row| row.job.id).collect();
        let mut jobs = self.session.core.list().await?;
        jobs.retain(|job| job.id != root && !known.contains(&job.id));
        let items = first_items_of(&missing, count, &jobs);
        let new = items.into_iter().zip(jobs);
        self.rows
            .extend(new.filter_map(|(item, job)| Some(Row::new(item?, job))));
        Ok(None)
    }

    /// Goes on with a link that holds one file, or one video, and no list.
    async fn only(&mut self, job: JobView) -> Answer<Option<End>> {
        if let Err(why) = self.items.numbers(1) {
            return self.refuse(job.id, why).await;
        }
        self.counted(1).await?;
        if job.details.awaiting_choice {
            let format = Choice::Selector(self.command.format().to_owned());
            match self.session.core.choose(job.id, format).await {
                Ok(()) => {}
                Err(CoreError::Failed(why)) => {
                    self.forget([job.id]).await?;
                    return Ok(Some(self.end(Err(Stop::failed(why.message)))));
                }
                Err(e) => return Err(e),
            }
        }
        let job = self.session.find(job.id).await?;
        self.rows.push(Row::new(1, job));
        Ok(None)
    }

    /// The list has this many items now, and the command goes on with it. If
    /// it had another number, the numbers may stand for other items.
    async fn counted(&mut self, count: usize) -> Answer<()> {
        if self.count != 0 && self.count != count {
            self.session.say(format_args!(
                "The list has {} now and had {} at the last run, so all are downloaded again. \
                 The finished files stay.",
                items_in_words(count),
                self.count
            ));
            let old: Vec<_> = self.rows.drain(..).map(|row| row.job.id).collect();
            self.forget(old).await?;
        }
        self.count = count;
        Ok(())
    }

    /// The command asks for items that the list doesn't have. What the last
    /// run left is not touched: the next look may bring the right list again.
    async fn refuse(&mut self, root: JobId, why: String) -> Answer<Option<End>> {
        self.forget([root]).await?;
        let stop = Stop::usage(why).with_next("`amd info <link>` lists what the link holds.");
        Ok(Some(self.end(Err(stop))))
    }

    /// The end of a run in which nothing was downloaded.
    fn end(&self, result: crate::Result<()>) -> End {
        End::new(!self.rows.is_empty(), result)
    }

    /// Waits until all are at their end.
    async fn follow(&mut self) -> Answer<End> {
        loop {
            if let Some(end) = self.too_many_for_one_name().await? {
                return Ok(end);
            }
            if self.rows.iter().all(|row| row.job.state.is_terminal()) {
                return Ok(self.finish().await);
            }
            let looking = !self.rows.iter().any(|row| is_running(&row.job.state));
            match self.session.next(looking).await? {
                Next::Interrupted => return self.stop().await,
                Next::Lagged => self.sync().await?,
                Next::Event(CoreEvent::Added(job) | CoreEvent::Changed(job)) => {
                    match self.rows.iter().position(|row| row.job.id == job.id) {
                        Some(at) => self.update(at, job),
                        // It is in the place of an item that is a list.
                        None => self.sync().await?,
                    }
                }
                Next::Event(CoreEvent::Removed(id)) if self.list == Some(id) => self.list = None,
                Next::Event(CoreEvent::Removed(id)) => {
                    if self.rows.iter().any(|row| row.job.id == id) {
                        self.sync().await?;
                    }
                }
                Next::Event(CoreEvent::Progress(batch)) => {
                    for p in &batch {
                        self.progress(p);
                    }
                }
                Next::Event(_) => {}
            }
        }
    }

    /// One path can't be that of several files.
    async fn too_many_for_one_name(&mut self) -> Answer<Option<End>> {
        if self.rows.len() < 2 || !matches!(self.command.dest, Dest::File { .. }) {
            return Ok(None);
        }
        let why = format!(
            "item {} is a list itself, and holds {}; use --dir instead of --output",
            self.rows[0].item,
            items_in_words(self.rows.len())
        );
        for row in self.rows.drain(..) {
            // Small ones may be complete by now, under names that nobody has
            // asked for.
            self.session.core.remove(row.job.id, true).await?;
        }
        Ok(Some(End::Nothing(Err(Stop::usage(why)))))
    }

    /// Reads the core's list again, which says in what places new jobs came.
    async fn sync(&mut self) -> Answer<()> {
        let jobs = self.session.core.list().await?;
        let old: Vec<_> = self.rows.iter().map(|row| (row.item, row.job.id)).collect();
        let items = items_of(&old, &jobs);
        let rows = std::mem::take(&mut self.rows).into_iter();
        let mut rows: HashMap<JobId, Row> = rows.map(|row| (row.job.id, row)).collect();
        for (job, item) in jobs.into_iter().zip(items) {
            let Some(item) = item else { continue };
            match rows.remove(&job.id) {
                Some(row) => {
                    self.rows.push(row);
                    self.update(self.rows.len() - 1, job);
                }
                None => {
                    self.rows.push(Row::new(item, job));
                    self.tell(self.rows.len() - 1);
                }
            }
        }
        if !self.rows.iter().map(|row| (row.item, row.job.id)).eq(old) {
            // The next run can do without: it takes what it doesn't know for
            // a part of the item that was in this place.
            let _ = self.save();
        }
        Ok(())
    }

    fn update(&mut self, at: usize, job: JobView) {
        let row = &mut self.rows[at];
        let begins = job.state == JobState::Probing && row.job.state != JobState::Probing;
        let ends = is_running(&row.job.state) && !is_running(&job.state);
        row.job = job;
        if begins || ends {
            // The wait for the page of the next item is one of its own.
            self.session.front.look = Look::again(self.session.screen());
        }
        self.tell(at);
    }

    /// Says that a download has begun, when it has. For one with a saved part
    /// that is not before the first progress, which tells whether it is of
    /// use.
    fn tell(&mut self, at: usize) {
        let row = &self.rows[at];
        if row.told || row.saved.is_some() || row.job.state != JobState::Downloading {
            return;
        }
        self.say_downloading(at, None);
        let asked = self.command.args.format.as_deref();
        if !self.told_no_sound
            && let Some(note) = no_sound(&self.rows[at].job, asked)
        {
            self.told_no_sound = true;
            self.session.say(note);
        }
    }

    fn say_downloading(&mut self, at: usize, saved: Option<(u64, bool)>) {
        let row = &mut self.rows[at];
        row.told = true;
        let words = downloading(&row.job, &self.command.dest, saved);
        self.session.say(format_args!("Item {}: {words}", row.item));
    }

    fn progress(&mut self, p: &JobProgress) {
        let Some(at) = self.rows.iter().position(|row| row.job.id == p.id) else {
            return;
        };
        let row = &mut self.rows[at];
        row.had_data |= p.downloaded > 0;
        if let Some(before) = row.saved {
            let Some(lost) = started_over(before, p) else {
                return;
            };
            row.saved = None;
            self.say_downloading(at, Some((before, lost)));
        }
        let done = self.rows.iter().filter(|row| row.job.state.is_terminal());
        let place = match self.rows.len() {
            1 => String::new(),
            n => format!("{} of {n}  ", done.count() + 1),
        };
        let state = &self.rows[at].job.state;
        self.meter.draw(self.session.screen(), &place, p, state);
    }

    /// The core tells of the jobs for a list a moment after it has made them.
    /// Of one that it hasn't told of when it stops, it never says where that
    /// stopped. So this waits for it, but not for long.
    async fn hear_of_all(&mut self) -> Answer<()> {
        let deadline = Instant::now() + LAST_WORDS;
        while self.list.is_some() {
            match timeout_at(deadline, self.session.next(false)).await {
                Ok(Ok(Next::Event(CoreEvent::Removed(id)))) if self.list == Some(id) => {
                    self.list = None;
                }
                Ok(Ok(Next::Event(_))) => {}
                Ok(Err(e)) => return Err(e),
                Ok(Ok(Next::Interrupted | Next::Lagged)) | Err(_) => break,
            }
        }
        // What was said meanwhile.
        self.sync().await
    }

    /// Ctrl-C.
    async fn stop(&mut self) -> Answer<End> {
        self.hear_of_all().await?;
        for event in self.session.pause().await {
            if let CoreEvent::Added(job) | CoreEvent::Changed(job) = event
                && let Some(row) = self.rows.iter_mut().find(|row| row.job.id == job.id)
            {
                row.job = job;
            }
        }
        if self.rows.iter().all(|row| row.job.state.is_terminal()) {
            return Ok(self.finish().await);
        }
        self.sort();
        let rows = std::mem::take(&mut self.rows);
        let has_begun = rows.iter().any(Row::has_begun);
        let mut waiting = Vec::new();
        let mut keep = false;
        for row in &rows {
            let item = row.item;
            if row.job.state.is_terminal() {
                keep |= self.say_end(row).keep;
            // The core hasn't said what became of one that is still running
            // here. The record has it, for the next run.
            } else if is_running(&row.job.state)
                || Left::of(&row.job, self.command.dest.folder()) != Left::Nothing
            {
                keep = true;
                let of_total = of_total(&row.job);
                self.session
                    .say(format_args!("Item {item}: stopped at {of_total}"));
            } else if row.has_begun() {
                self.session.say(format_args!(
                    "Item {item}: stopped; nothing could be kept, so it starts over"
                ));
            } else {
                waiting.push(item);
            }
        }
        if !waiting.is_empty() && waiting.len() < rows.len() {
            let waiting = Items::from_numbers(waiting);
            self.session.say(format_args!("Not begun: {waiting}"));
        }
        let folder = self.command.dest.folder();
        let is_folder_gone = has_begun && !folder.is_dir();
        let shown = folder.display();
        let next = match self.session.unsaved() {
            _ if !keep && !has_begun => "Cancelled before anything was downloaded.".to_owned(),
            _ if !keep && is_folder_gone => folder_is_gone(folder),
            _ if !keep => "Stopped. Nothing could be kept, so the next run starts over.".to_owned(),
            Some(why) => {
                let gone = match is_folder_gone {
                    true => format!("The folder {shown} is gone. "),
                    false => String::new(),
                };
                format!("{gone}The progress couldn't be saved: {why}. The next run may start over.")
            }
            None if is_folder_gone => format!("Stopped. {}", folder_may_come_back(folder)),
            None => "Paused. Run the same command again to go on from here.".to_owned(),
        };
        self.session.say(next);
        Ok(End::new(keep, Err(Stop::Interrupted)))
    }

    /// All are at their end: one line for each, and what that means for the
    /// command.
    async fn finish(&mut self) -> End {
        self.sort();
        let all = self.items_where(|_| true).len();
        let rows = std::mem::take(&mut self.rows);
        // Failures that leave nothing behind, and nothing else.
        let mut is_useless = true;
        for row in &rows {
            is_useless &= self.explain(row).is_some_and(|failed| !failed.keep);
        }
        if is_useless {
            // After Ctrl-C the core has stopped and can't take the partial
            // files away; then the record that names them stays too.
            for row in &rows {
                is_useless &= self.session.forget(row.job.id).await;
            }
        } else if rows.iter().any(|row| row.job.state != JobState::Completed) {
            // Only a core that has stopped tells whether the progress is
            // saved.
            self.session.shut_down().await;
        }
        let mut failed = Vec::new();
        for row in &rows {
            if !self.say_end(row).is_saved {
                failed.push(row.item);
            }
        }
        failed.dedup();
        if failed.is_empty() {
            return End::Nothing(Ok(()));
        }
        let mut stop = Stop::failed(format!(
            "{} of {} failed: {}",
            failed.len(),
            items_in_words(all),
            Items::from_numbers(failed)
        ));
        if let Some(why) = self.session.unsaved() {
            stop = stop.with_next(format!(
                "The progress couldn't be saved: {why}. The next run may start over."
            ));
        } else if !is_useless {
            let folder = self.command.dest.folder();
            let was_there = rows.iter().any(Row::has_begun);
            stop = stop.with_next(match was_there && !folder.is_dir() {
                true => folder_may_come_back(folder),
                false => "The same command tries again what failed, and only that.".to_owned(),
            });
        }
        End::new(!is_useless, Err(stop))
    }

    /// Says what came of a download that is at its end, and puts the file in
    /// its place.
    fn say_end(&mut self, row: &Row) -> Ended {
        let item = row.item;
        if let Some(failed) = self.explain(row) {
            let why = failed.stop.words().map_or("", |words| &words.why);
            let kept = match self.session.unsaved() {
                None if Left::of(&row.job, self.command.dest.folder()) == Left::There => {
                    format!(" ({} kept)", of_total(&row.job))
                }
                _ => String::new(),
            };
            // The site has a say in it.
            let why = ui::printable(&log::bare_links(why));
            self.session
                .say(format_args!("Item {item}: failed{kept}: {why}"));
            return Ended {
                is_saved: false,
                keep: failed.keep,
            };
        }
        let place = match &row.job.dest {
            // It can be long ago that it was complete.
            Some(saved) if is_gone(saved) => Err(format!(
                "{} was saved, and isn't there any more",
                self.command.dest.shown(saved).display()
            )),
            Some(saved) => self.command.dest.place(saved),
            None => Err("the core didn't say where it saved the file".into()),
        };
        let is_saved = place.is_ok();
        match place {
            Ok(placed) => {
                let size = ui::bytes(row.job.downloaded);
                self.session.say(format_args!(
                    "Item {item}: saved {} ({size})",
                    placed.path.display()
                ));
                if let Some(note) = placed.note() {
                    self.session.say(note);
                }
                if let Some(remark) = self.command.dest.remark(&placed.path) {
                    self.session.say(remark);
                }
            }
            Err(why) => self.session.say(format_args!("Item {item}: failed: {why}")),
        }
        Ended {
            is_saved,
            keep: true,
        }
    }

    /// Why it failed. `None`: it hasn't.
    fn explain(&self, row: &Row) -> Option<Failed> {
        let JobState::Failed { reason } = &row.job.state else {
            return None;
        };
        let folder = self.command.dest.folder();
        let unsaved = self.session.unsaved();
        Some(failure::explain(
            &row.job,
            reason,
            row.had_data,
            folder,
            unsaved,
        ))
    }

    /// Puts the rows in the order of the list. After a second choice the
    /// core has them in another one.
    fn sort(&mut self) {
        self.rows.sort_by_key(|row| row.item);
    }

    /// The items for which `is_so` is true of everything that came of them.
    fn items_where(&self, is_so: impl Fn(&Row) -> bool) -> Vec<usize> {
        let mut items: Vec<_> = self.rows.iter().map(|row| row.item).collect();
        items.sort_unstable();
        items.dedup();
        let not = self.rows.iter().filter(|row| !is_so(row));
        let not: HashSet<_> = not.map(|row| row.item).collect();
        items.retain(|item| !not.contains(item));
        items
    }

    fn save(&self) -> crate::Result<()> {
        let note = Note {
            options: Options::of(self.command),
            count: self.count,
            rows: self.rows.iter().map(|row| (row.item, row.job.id)).collect(),
        };
        self.command.record.save_note(NOTE, &note.to_string())
    }
}

/// What a line about the end of a download said.
struct Ended {
    /// The file is where it belongs.
    is_saved: bool,
    /// There is something that the next run can use.
    keep: bool,
}

fn is_running(state: &JobState) -> bool {
    matches!(state, JobState::Downloading | JobState::Finalizing)
}

/// A file that can't be looked at just now is not gone.
fn is_gone(file: &Path) -> bool {
    let found = file.symlink_metadata();
    found.is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

/// What to say when the folder went away, and files that are complete, or
/// enough of one, with it.
fn folder_may_come_back(folder: &Path) -> String {
    format!(
        "The folder {} is gone. If it comes back, the same command goes on with what is in it.",
        folder.display()
    )
}

fn items_in_words(n: usize) -> String {
    match n {
        1 => "1 item".to_owned(),
        n => format!("{n} items"),
    }
}

/// Which options the jobs were added with, see [`options_key`]. Another
/// format makes other files of all items; other headers, a fresh cookie say,
/// matter only to those that aren't finished.
#[derive(Debug, PartialEq, Eq)]
struct Options {
    format: String,
    headers: String,
}

impl Options {
    fn of(command: &Command) -> Self {
        Self {
            format: options_key(&[], command.format()),
            headers: options_key(&command.args.headers, ""),
        }
    }
}

/// What the next run has to know that the core doesn't.
#[derive(Debug, PartialEq, Eq)]
struct Note {
    options: Options,
    /// How many items the list has.
    count: usize,
    /// The item of each job, in the order of the core.
    rows: Vec<(usize, JobId)>,
}

/// The first word of a note. Another version may write other notes.
const FIRST: &str = "items-1";

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Options { format, headers } = &self.options;
        writeln!(f, "{FIRST} {format} {headers} {}", self.count)?;
        for (item, job) in &self.rows {
            writeln!(f, "{item} {job}")?;
        }
        Ok(())
    }
}

impl Note {
    /// `None`: it is damaged, or of another version.
    fn read(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let mut first = lines.next()?.split(' ');
        if first.next()? != FIRST {
            return None;
        }
        let options = Options {
            format: first.next()?.to_owned(),
            headers: first.next()?.to_owned(),
        };
        let count = first.next()?.parse().ok()?;
        let row = |line: &str| {
            let (item, job) = line.split_once(' ')?;
            Some((item.parse().ok()?, job.parse().ok()?))
        };
        Some(Self {
            options,
            count,
            rows: lines.map(row).collect::<Option<_>>()?,
        })
    }
}

/// The item of each of `jobs`, which are in the core's order. `known`: what
/// is known of them so far, in the same order. `None`: it is of no item.
///
/// A job that isn't known came in the place of one that is gone: of an item
/// that is a list itself.
fn items_of(known: &[(usize, JobId)], jobs: &[JobView]) -> Vec<Option<usize>> {
    let place = |job: &JobView| known.iter().position(|(_, id)| *id == job.id);
    let items: Vec<_> = known.iter().map(|(item, _)| *item).collect();
    fill(&items, jobs, &jobs.iter().map(place).collect::<Vec<_>>())
}

/// The item of each of `jobs`, which the core has just made of the items
/// `chosen` from a list of `count`. One of them may have turned out to be a
/// list by now.
fn first_items_of(chosen: &[usize], count: usize, jobs: &[JobView]) -> Vec<Option<usize>> {
    let place = |job: &JobView| {
        let place = job.details.playlist.as_ref()?;
        let item = place.index + 1;
        (place.count == count).then_some(())?;
        chosen.iter().position(|chosen| *chosen == item)
    };
    let places = match jobs.len() == chosen.len() {
        true => vec![None; jobs.len()],
        false => jobs.iter().map(place).collect(),
    };
    fill(chosen, jobs, &places)
}

/// `places`: which of `items` a job belongs to, where that is known. The jobs
/// between two of those share what is between them in `items`.
fn fill(items: &[usize], jobs: &[JobView], places: &[Option<usize>]) -> Vec<Option<usize>> {
    let mut out = Vec::with_capacity(jobs.len());
    // The first of the items that nothing has been found for.
    let mut from = 0;
    while out.len() < jobs.len() {
        let at = out.len();
        if let Some(place) = places[at] {
            out.push(items.get(place).copied());
            from = place + 1;
            continue;
        }
        let rest = &places[at..];
        let len = rest.iter().take_while(|place| place.is_none()).count();
        let to = rest.get(len).copied().flatten().unwrap_or(items.len());
        let open = items.get(from..to).unwrap_or_default();
        let index = |job: &JobView| job.details.playlist.as_ref().map(|place| place.index);
        let mut n = 0;
        for (i, job) in jobs[at..at + len].iter().enumerate() {
            // One job for each, or the next list begins.
            if i > 0 && (len == open.len() || index(job) <= index(&jobs[at + i - 1])) {
                n = (n + 1).min(open.len().saturating_sub(1));
            }
            out.push(open.get(n).copied());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_core::{JobDetails, PlaylistPlace};

    use super::*;

    /// A job for the item with this index in a list of `count`.
    fn job(index: usize, count: usize) -> JobView {
        let mut place = PlaylistPlace::default();
        (place.index, place.count) = (index, count);
        let mut details = JobDetails::default();
        details.playlist = Some(place);
        JobView {
            id: JobId::new(),
            url: String::new(),
            name: String::new(),
            dest: None,
            state: JobState::Queued,
            total: None,
            downloaded: 0,
            created_at: 0,
            details,
        }
    }

    #[test]
    fn the_first_jobs_are_the_chosen_items_in_their_order() {
        let jobs = [job(1, 5), job(3, 5), job(4, 5)];
        let of = |jobs: &[JobView]| first_items_of(&[2, 4, 5], 5, jobs);
        assert_eq!(of(&jobs), [Some(2), Some(4), Some(5)]);
        // The second was a list of three, and that was seen at once.
        let [first, _, last] = jobs;
        let jobs = [first, job(0, 3), job(1, 3), job(2, 3), last];
        assert_eq!(of(&jobs), [Some(2), Some(4), Some(4), Some(4), Some(5)]);
    }

    #[test]
    fn what_comes_of_an_item_counts_as_that_item() {
        let jobs: Vec<_> = [(0, 9), (1, 9), (2, 9), (3, 9)]
            .map(|(i, n)| job(i, n))
            .into();
        let known: Vec<_> = [1, 2, 3, 4]
            .into_iter()
            .zip(jobs.iter().map(|j| j.id))
            .collect();
        assert_eq!(items_of(&known, &jobs), [1, 2, 3, 4].map(Some));
        let [one, _, _, four] = <[JobView; 4]>::try_from(jobs).unwrap();
        // Two lists in a row, in the places of the second and the third.
        let jobs = [
            one,
            job(0, 2),
            job(1, 2),
            job(0, 3),
            job(1, 3),
            job(2, 3),
            four,
        ];
        assert_eq!(items_of(&known, &jobs), [1, 2, 2, 3, 3, 3, 4].map(Some));
        // One each.
        let [one, a, _, b, .., four] = jobs;
        let jobs = [one, a, b, four, job(0, 1)];
        // The last one came from nowhere, and nobody has asked for it.
        assert_eq!(
            items_of(&known, &jobs),
            [Some(1), Some(2), Some(3), Some(4), None]
        );
        assert_eq!(items_of(&[], &jobs), [None; 5]);
    }

    #[test]
    fn a_note_says_what_was_written() {
        let note = Note {
            options: Options {
                format: "f".into(),
                headers: "h".into(),
            },
            count: 5,
            rows: vec![(2, JobId::new()), (4, JobId::new()), (4, JobId::new())],
        };
        let text = note.to_string();
        assert_eq!(Note::read(&text), Some(note));
        for broken in ["", "x", "items-2 f h 5", "items-1 f h", "items-1 f h five"] {
            assert_eq!(Note::read(broken), None, "{broken:?}");
        }
        assert_eq!(Note::read(&text[..text.len() - 9]), None);
    }
}
