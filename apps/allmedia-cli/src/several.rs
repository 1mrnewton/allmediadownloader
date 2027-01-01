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
    Ask, Choice, CoreError, CoreEvent, FailureKind, Inspection, JobId, JobProgress, JobState,
    JobView,
};
use tokio::time::{Instant, timeout_at};

use crate::{
    dest::{Dest, options_key},
    failure::{self, COMES_BACK, Failed, Left, RetryAfter},
    ffmpeg, formats,
    get::{Command, End, downloading, no_sound, of_total, started_over, still_away},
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
        self.told || self.had_data || self.job.dest.is_some()
    }

    /// There is something of it that the next run can use, or was when
    /// `folder` could last be seen.
    fn has_some(&self, folder: &Path) -> bool {
        let has_saved = || failure::saved(&self.job) > 0;
        self.job.state == JobState::Completed
            || (has_saved() && Left::of(&self.job, folder) != Left::Nothing)
    }

    /// The same, and it is in the `folder` that was there and is gone, whether
    /// or not there is another one by now.
    fn is_in_gone(&self, folder: &Path) -> bool {
        match self.job.state {
            JobState::Completed => self.is_missing(folder),
            _ => self.has_some(folder) && Left::of(&self.job, folder) == Left::Away,
        }
    }

    /// What it left in `folder` was there at its end, and isn't any more.
    fn is_missing(&self, folder: &Path) -> bool {
        match self.job.state {
            JobState::Completed => self.job.dest.as_deref().is_some_and(is_gone),
            _ => self.job.downloaded > 0 && Left::of(&self.job, folder) == Left::Nothing,
        }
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
        let Command { dest, record, .. } = self.command;
        // Before anything is forgotten.
        if let Some(stop) = still_away(self.session, &jobs, dest, record).await? {
            return Ok(Some(End::Kept(Err(stop))));
        }
        let note = std::fs::read_to_string(record.note(NOTE));
        let note = note.ok().and_then(|note| Note::read(&note));
        let Some(note) = note else {
            self.forget(jobs.iter().map(|job| job.id)).await?;
            return Ok(None);
        };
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
        let items = items_of(&note.rows, note.count, &jobs);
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
        let mut request = self.command.request();
        request.ask = Ask::Always;
        let root = self.session.core.add(request).await?;
        let mut job = self.session.find(root).await?;
        while !job.details.awaiting_choice {
            match &job.state {
                JobState::Failed { reason } => {
                    let folder = self.command.dest.folder();
                    let mut stop = failure::explain(&job, reason, false, folder, None).stop;
                    if job.details.failure == Some(FailureKind::NeedsFfmpeg) {
                        stop = stop.with_first(ffmpeg::HOW);
                    }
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
        let (count, left_out) = match self.session.core.choices(root).await? {
            Inspection::Playlist(list) => (list.entries.len(), ui::left_out(&list.left_out)),
            _ => return self.only(job).await,
        };
        if let Some(missing) = left_out {
            self.session.say(format_args!("{missing}."));
        }
        // Says what is wrong with the numbers, if something is.
        if let Err(why) = self.items.numbers(count) {
            return self.refuse(root, why).await;
        }
        self.counted(count).await?;
        // If this run ends before it can write down which jobs come of the
        // choice, the next one goes by their places in a list of this length.
        if let Err(e) = self.save() {
            return Ok(Some(self.end(Err(e))));
        }
        let missing = self.missing().unwrap_or_default();
        let choice = Choice::Items {
            items: missing.iter().map(|item| item - 1).collect(),
            // The one of the command.
            selector: None,
        };
        match self.session.core.choose(root, choice).await {
            Ok(()) => {}
            Err(CoreError::InvalidItems(why)) => return self.refuse(root, why).await,
            Err(e @ CoreError::TooManyItems { .. }) => {
                self.forget([root]).await?;
                return Ok(Some(self.end(Err(e.into()))));
            }
            Err(e) => return Err(e),
        }
        self.list = Some(root);
        let known: HashSet<JobId> = self.rows.iter().map(|row| row.job.id).collect();
        let mut jobs = self.session.core.list().await?;
        jobs.retain(|job| job.id != root && !known.contains(&job.id));
        let items = items_of(&[], count, &jobs);
        let new = items.into_iter().zip(jobs);
        self.rows
            .extend(new.filter_map(|(item, job)| Some(Row::new(item?, job))));
        Ok(None)
    }

    /// Goes on with a link that holds one file, or one video, and no list.
    async fn only(&mut self, job: JobView) -> Answer<Option<End>> {
        if let Some(missing) = ui::left_out(&job.details.left_out) {
            self.session.say(format_args!("{missing}."));
        }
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
                    let stop = match why.kind {
                        FailureKind::NeedsFfmpeg => {
                            Stop::failed(ffmpeg::NEEDED).with_next(ffmpeg::HOW)
                        }
                        _ if formats::is_no_match(&why.message) => {
                            Stop::failed(why.message).with_next(formats::LISTED)
                        }
                        _ => Stop::failed(why.message),
                    };
                    return Ok(Some(self.end(Err(stop))));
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
        let items = items_of(&old, self.count, &jobs);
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
            // The next run can do without: the core tells it of which items
            // they are.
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
        let job = &self.rows[at].job;
        let by = self.session.core.limited();
        self.meter
            .draw(self.session.screen(), by.as_ref(), &place, p, job);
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
        // Their files are in a folder that was away, if only partial ones of
        // no use. The next run looks for them.
        let has_files = (rows.iter()).any(|row| row.job.details.out_of_reach.is_some());
        for row in &rows {
            let item = row.item;
            if row.job.state.is_terminal() {
                keep |= self.say_end(row).keep;
            // The core hasn't said what became of one that is still running
            // here. The record has it, for the next run.
            } else if is_running(&row.job.state) || row.has_some(self.command.dest.folder()) {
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
        let is_folder_gone = is_folder_gone(&rows, folder);
        let has_some = rows.iter().any(|row| row.is_in_gone(folder));
        let next = match self.session.unsaved() {
            _ if !keep && !has_begun => "Cancelled before anything was downloaded.".to_owned(),
            _ if is_folder_gone && !has_some => {
                format!("Stopped. {}", folder_went_away(&rows, folder))
            }
            _ if !keep => "Stopped. Nothing could be kept, so the next run starts over.".to_owned(),
            Some(why) => {
                let gone = match is_folder_gone {
                    true => format!("The {}. ", failure::gone(folder)),
                    false => String::new(),
                };
                format!("{gone}The progress couldn't be saved: {why}. The next run may start over.")
            }
            None if is_folder_gone => format!("Stopped. {}", folder_went_away(&rows, folder)),
            None => {
                let next = "Paused. Run the same command again to go on from here.";
                format!("{next}{}", if_missing(&rows, folder))
            }
        };
        self.session.say(next);
        Ok(End::new(keep || has_files, Err(Stop::Interrupted)))
    }

    /// All are at their end: one line for each, and what that means for the
    /// command.
    async fn finish(&mut self) -> End {
        self.sort();
        let all = self.items_where(|_| true).len();
        let rows = std::mem::take(&mut self.rows);
        let folder = self.command.dest.folder();
        // Failures that leave nothing behind, and nothing else.
        let mut is_useless = true;
        for row in &rows {
            let is_kept = self.explain(row).is_none_or(|failed| failed.keep);
            is_useless &= !is_kept && !row.is_missing(folder);
        }
        if is_useless {
            // After Ctrl-C the core has stopped and can't take the partial
            // files away; then the record that names them stays too.
            for row in &rows {
                is_useless &= self.session.forget(&row.job).await;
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
            stop = stop.with_next(match is_folder_gone(&rows, folder) {
                true => folder_went_away(&rows, folder),
                false => {
                    let next = "The same command tries again what failed, and only that.";
                    format!("{next}{}", if_missing(&rows, folder))
                }
            });
        }
        // Of several, the last one is when all of them can be had.
        let facts = rows.iter().map(|row| &row.job.details.facts);
        if let Some(after) = RetryAfter::of(facts.filter_map(|facts| facts.retry_at).max()) {
            stop = stop.with_first(format!("{after}."));
        }
        // Another format is one for each of the items. So which one would do
        // is not looked up.
        let needs = |row: &Row| row.job.details.failure == Some(FailureKind::NeedsFfmpeg);
        if rows.iter().any(needs) {
            stop = stop.with_first(ffmpeg::HOW);
        }
        let has_none = |row: &Row| match &row.job.state {
            JobState::Failed { reason } => formats::is_no_match(reason),
            _ => false,
        };
        if rows.iter().any(has_none) {
            stop = stop.with_first(formats::OF_ITEMS);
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
            asked: Some(Asked {
                download: self.command.download(),
                items: self.items.to_string(),
            }),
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

/// Whether what the `rows` have written is not where it was. The next of them
/// can have made the `folder` again.
fn is_folder_gone(rows: &[Row], folder: &Path) -> bool {
    match folder.is_dir() {
        false => rows.iter().any(Row::has_begun),
        true => (rows.iter()).any(|row| Left::of(&row.job, folder) == Left::Away),
    }
}

/// What to say behind the last words when there is a `folder`, and something
/// of the `rows` is not in it any more. It can have been taken away, or be on
/// a disk that went away between two downloads and has left the folder.
fn if_missing(rows: &[Row], folder: &Path) -> String {
    match rows.iter().any(|row| row.is_missing(folder)) {
        false => String::new(),
        true => format!(
            " If the folder {} was on a disk that is not connected now, connect that first.",
            folder.display()
        ),
    }
}

/// The last words when the folder went away. Only for what is in that one can
/// they promise anything.
fn folder_went_away(rows: &[Row], folder: &Path) -> String {
    let gone = failure::gone(folder);
    let others = start_over_then(rows, folder);
    match rows.iter().any(|row| row.is_in_gone(folder)) {
        true => format!(
            "The {gone}. {COMES_BACK}, and the same command goes on with what is in it.{others}"
        ),
        false if others.is_empty() => failure::away_with_nothing(folder),
        false => format!(
            "The {gone}. If it was on a disk, connect that first, and the same command starts \
             over.{others}"
        ),
    }
}

/// What becomes of the items that were saved in the `folder` that is there now
/// when the one they were to go to is back in its place: the next run finds
/// nothing of them there. Goes behind words that say to bring that back.
fn start_over_then(rows: &[Row], folder: &Path) -> String {
    let is_here = |row: &&Row| row.has_some(folder) && !row.is_in_gone(folder);
    let mut items: Vec<_> = rows.iter().filter(is_here).map(|row| row.item).collect();
    items.dedup();
    let n = items.len();
    let items = Items::from_numbers(items);
    let (start, them) = match n {
        0 => return String::new(),
        1 => (format!("Item {items} starts"), "it"),
        _ => (format!("Items {items} start"), "them"),
    };
    format!(" {start} over then: what was saved of {them} is in the folder that is there now.")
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

/// What a run was asked for. One with other items has a record of its own, so
/// this is all it can know of the others.
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    /// [`Dest::key`] without items.
    download: String,
    items: String,
}

/// The items of the last run that is not finished, had the same `download`
/// ([`Dest::key`] without items) and has left its record in `folder`.
pub(crate) fn unfinished(folder: &Path, download: &str) -> Option<String> {
    let found = std::fs::read_dir(folder).ok()?.flatten().filter_map(|e| {
        let name = e.file_name();
        let database = name.to_str()?.strip_suffix(&format!(".{NOTE}"))?;
        // One that was set aside is not gone on with.
        let is_kept = !database.strip_suffix(".sqlite3")?.contains('.');
        let note = Note::read(&std::fs::read_to_string(e.path()).ok()?)?;
        let asked = note.asked.filter(|asked| asked.download == download)?;
        let is_kept = is_kept && folder.join(database).exists();
        is_kept.then_some((e.metadata().ok()?.modified().ok()?, asked.items))
    });
    found.max().map(|(_, items)| items)
}

/// What the next run has to know that the core doesn't.
#[derive(Debug, PartialEq, Eq)]
struct Note {
    options: Options,
    /// How many items the list has.
    count: usize,
    /// `None`: an older version wrote the note.
    asked: Option<Asked>,
    /// The item of each job, in the order of the core.
    rows: Vec<(usize, JobId)>,
}

/// The first word of a note. Another version may write other notes.
const FIRST: &str = "items-1";

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Options { format, headers } = &self.options;
        write!(f, "{FIRST} {format} {headers} {}", self.count)?;
        // An older version doesn't look further than the number.
        if let Some(Asked { download, items }) = &self.asked {
            write!(f, " {download} {items}")?;
        }
        writeln!(f)?;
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
        let asked = first
            .next()
            .zip(first.next())
            .map(|(download, items)| Asked {
                download: download.to_owned(),
                items: items.to_owned(),
            });
        let row = |line: &str| {
            let (item, job) = line.split_once(' ')?;
            Some((item.parse().ok()?, job.parse().ok()?))
        };
        Some(Self {
            options,
            count,
            asked,
            rows: lines.map(row).collect::<Option<_>>()?,
        })
    }
}

/// The item of each of `jobs` in the user's list of `count`. `known`: the jobs
/// whose items are known. `None`: it is of no item, as the job for the list
/// itself.
///
/// The core tells at which place of that list a job began, however many lists
/// further down it is from.
fn items_of(known: &[(usize, JobId)], count: usize, jobs: &[JobView]) -> Vec<Option<usize>> {
    let known: HashMap<JobId, usize> = known.iter().map(|(item, id)| (*id, *item)).collect();
    let item = |job: &JobView| {
        if let Some(item) = known.get(&job.id) {
            return Some(*item);
        }
        let place = job.details.playlist.as_ref()?;
        match count {
            // It may have been no list when it was chosen, and be one now.
            1 => Some(1),
            _ => Some(place.path.first()? + 1),
        }
    };
    jobs.iter().map(item).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_core::{JobDetails, PlaylistPlace};

    use super::*;

    /// A job for what is at this place: in the user's list, in the list that
    /// is there, and so on.
    fn job(path: &[usize]) -> JobView {
        let mut details = JobDetails::default();
        if let Some(index) = path.last() {
            let mut place = PlaylistPlace::default();
            (place.path, place.index) = (path.to_owned(), *index);
            // Of no use: every list here has as many.
            place.count = 3;
            details.playlist = Some(place);
        }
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
    fn the_first_jobs_are_the_chosen_items() {
        let jobs = [job(&[1]), job(&[3]), job(&[4])];
        assert_eq!(items_of(&[], 5, &jobs), [2, 4, 5].map(Some));
        // The second was a list, and that was seen at once. It has as many
        // items as the one it is in.
        let jobs = [job(&[1, 0]), job(&[1, 1]), job(&[1, 2]), job(&[2])];
        assert_eq!(items_of(&[], 3, &jobs), [2, 2, 2, 3].map(Some));
    }

    #[test]
    fn what_comes_of_an_item_counts_as_that_item() {
        let jobs = [job(&[0]), job(&[1]), job(&[2])];
        let known = [(1, jobs[0].id), (2, jobs[1].id), (3, jobs[2].id)];
        assert_eq!(items_of(&known, 3, &jobs), [1, 2, 3].map(Some));
        let [one, ..] = jobs;
        // The job for a list is of no item.
        let jobs = [one, job(&[]), job(&[1, 2, 0]), job(&[1, 2, 1]), job(&[2])];
        assert_eq!(
            items_of(&known, 3, &jobs),
            [Some(1), None, Some(2), Some(2), Some(3)]
        );
    }

    #[test]
    fn what_was_no_list_is_one_item_also_when_it_becomes_one() {
        let alone = job(&[]);
        let known = [(1, alone.id)];
        assert_eq!(items_of(&known, 1, &[alone]), [Some(1)]);
        let jobs = [job(&[0]), job(&[1]), job(&[])];
        assert_eq!(items_of(&known, 1, &jobs), [Some(1), Some(1), None]);
    }

    #[test]
    fn a_note_says_what_was_written() {
        let mut note = Note {
            options: Options {
                format: "f".into(),
                headers: "h".into(),
            },
            count: 5,
            asked: Some(Asked {
                download: "d".into(),
                items: "2,4".into(),
            }),
            rows: vec![(2, JobId::new()), (4, JobId::new()), (4, JobId::new())],
        };
        let text = note.to_string();
        let old = text.replacen(" d 2,4\n", "\n", 1);
        assert_eq!(Note::read(&text).as_ref(), Some(&note));
        // As an older version writes it.
        note.asked = None;
        assert_eq!(Note::read(&old), Some(note));
        for broken in ["", "x", "items-2 f h 5", "items-1 f h", "items-1 f h five"] {
            assert_eq!(Note::read(broken), None, "{broken:?}");
        }
        assert_eq!(Note::read(&text[..text.len() - 9]), None);
    }
}
