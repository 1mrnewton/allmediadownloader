//! The queue and the life of a run: starting queued jobs, and the messages a
//! job's task sends back until it has finished.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use allmedia_engine::SpeedMeter;
use allmedia_extract::Selector;
use allmedia_net::Url;
use allmedia_store::{JobId, JobState, ProgressUpdate};
use tracing::{info, warn};

use super::{
    Actor, Entry, Phase, Run,
    jobs::{remove_file_quietly, remove_if_empty, remove_work_folder},
    progress::resume_update,
    save::Part,
    timetable::{expected_name, sort},
};
use crate::{
    CoreError, DiskProblem, Failure, FailureKind,
    caught::{self, Decided},
    choice::Offer,
    failure::{CRASHED, Data, RunFailure},
    media::{Facts, Plan, link_request},
    naming::{
        Place, first_good, is_empty_file, next_dest, part_path, reserve_again, reserve_dest,
        work_path,
    },
    saved::{
        FileId, FileMark, Home, HomeId, Kept, Look, MadeFolder, OnDisk, Saved, is_other_part,
        is_own_part,
    },
    task::{Ended, Given, Internal, JobTask, Lists},
};

/// What a run that did not complete has left on disk.
struct Left {
    /// Whether what was saved about the download still describes something.
    data: OnDisk,
    /// The bytes that says, if anything was saved.
    downloaded: Option<u64>,
    /// The partial file, if there is one, is the job's.
    is_ours: bool,
}

impl Left {
    /// `resume` is what is to be saved about the job, and `home` its folder
    /// as it was. `None`: the run has ended before it got there.
    ///
    /// Nothing is read for this, since every other job waits meanwhile. The
    /// next run looks into the file before it goes on with it ([`Kept`]).
    fn after(entry: &Entry, resume: Option<&str>, data: Data, home: Option<&Home>) -> Self {
        let saved = resume.and_then(|json| Saved::read(json).ok());
        let downloaded = saved.as_ref().map(Saved::downloaded);
        let left = |data, is_ours| Self {
            data,
            downloaded,
            is_ours,
        };
        let Some(dest) = entry.rec.dest.as_deref() else {
            return left(OnDisk::There, false);
        };
        if !dest.parent().is_some_and(Path::is_dir) {
            // Whatever became of the data: the file is there again when the
            // folder is, and is the job's to go on with or to write anew.
            return left(OnDisk::Away, true);
        }
        let part = part_path(dest);
        // Another disk is in its place, or none. If it is back already, under
        // another number, the job's own file tells. And if its own disk is
        // there under the other, that one was away before, and is back.
        let has_moved = home.is_some_and(|home| !home.is_still(dest));
        if has_moved && !entry.has_made(&part) && entry.has_its_disk(dest) != Some(true) {
            return left(OnDisk::Away, true);
        }
        let is_ours = match data {
            // It was there and then not. The folder may be back by now.
            Data::Gone => entry.has_made(&part),
            Data::Kept | Data::Useless => {
                let saved = saved.as_ref();
                (is_empty_file(&part) || entry.may_have_kept(&part))
                    && is_own_part(entry.meta.part, saved, &part, Look::Size)
                    && !entry.meta.released
            }
        };
        // The run has not got to the folder: that there is one says nothing
        // about the disk.
        let is_elsewhere = home.is_none() && entry.is_elsewhere(dest, None);
        let is_lost = match (&saved, data) {
            (_, Data::Useless) => true,
            // One that has no bytes has no use for its file.
            (Some(saved), _) if saved.downloaded() > 0 => {
                let is_file = matches!(saved, Saved::File(_));
                let on_disk = saved.on_disk(dest, entry.rec.id, Look::Size);
                (is_file && !is_ours) || on_disk != OnDisk::There
            }
            // But it has to be known until it can be taken away.
            (_, data) => data == Data::Gone || is_elsewhere,
        };
        let data = match is_lost {
            true if is_elsewhere && data == Data::Kept => OnDisk::Away,
            true => OnDisk::Gone,
            false => OnDisk::There,
        };
        left(data, is_ours)
    }
}

impl Actor {
    /// Starts queued jobs, oldest first, while there are free slots in their
    /// queues. One that waits for its time is passed over, and one that the user
    /// has started by hand needs no slot. What is behind a new link is read
    /// before that: see `reading`.
    pub(super) async fn schedule(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        // Without a network one after the other would only fail. They go on
        // when it is back.
        if !self.row_facts.network.is_down() {
            self.start_what_is_ready().await;
        }
        // Told on the next progress tick.
        self.queue_moved = true;
        self.settle();
    }

    async fn start_what_is_ready(&mut self) {
        self.read_what_is_new().await;
        let mut taken = self.taken_places();
        for id in self.order.clone() {
            let Some(entry) = self.jobs.get(&id) else {
                continue;
            };
            let queue = entry.rec.queue;
            if self.will_want_a_place(entry) {
                *taken.entry(queue).or_default() += 1;
            } else if self.may_start(entry, &taken) {
                self.start(id, false).await;
                // A job that could not even be started has failed and
                // holds no slot: the next one in line gets it now, not at
                // whatever happens next.
                if self.jobs.get(&id).is_some_and(|e| e.run.is_some()) {
                    *taken.entry(queue).or_default() += 1;
                }
            }
        }
    }

    /// `only_reads`: the run ends when it is known what there is to download,
    /// and takes no slot.
    pub(super) async fn start(&mut self, id: JobId, only_reads: bool) {
        if self.start_torrent(id).await {
            return;
        }
        let ready = self.take_ready(id).filter(|_| !only_reads);
        let goes_on = ready.as_ref().is_some_and(|kept| kept.is_new);
        let Some(entry) = self.jobs.get(&id) else {
            return;
        };
        let url = match Url::parse(&entry.rec.url) {
            Ok(u) => u,
            Err(e) => {
                // `add` checks every link, so this one was not saved by it.
                let failure = Failure::new(FailureKind::Internal, format!("invalid link: {e}"));
                self.fail(id, failure).await;
                return;
            }
        };
        let resume = entry.rec.resume.as_deref().and_then(|json| {
            Saved::read(json)
                .inspect_err(|e| {
                    warn!(%id, "couldn't read the saved progress; starting over: {e}");
                })
                .ok()
        });
        let selector = match self.selector_of(entry) {
            Ok(selector) => selector,
            Err(failure) => {
                self.fail(id, failure).await;
                return;
            }
        };
        let plan = Plan {
            selector,
            remembered: entry.meta.format.clone(),
            item: entry.meta.item.clone(),
        };
        let (link, sent) = (self.cookies).with(link_request(url, &entry.rec.headers));
        let ask = entry.question(self.preferences.ask_quality());
        let job = JobTask {
            id,
            generation: self.next_generation,
            engine: self.engine.clone(),
            media: self.media.clone(),
            itx: self.itx.clone(),
            link,
            sent,
            caught: entry.meta.caught.clone(),
            plan,
            ask,
            chosen: entry.meta.chosen && entry.rec.dest.is_none(),
            chose_items: entry.meta.items.is_some(),
            lists: match entry.meta.no_expand {
                _ if entry.rec.dest.is_some() => Lists::HasFile,
                true => Lists::Refuse,
                false => Lists::Expand,
            },
            connections: usize::from(entry.rec.connections.max(1)),
            opens_torrents: !entry.meta.keep_torrent_file
                && (entry.rec.dest.is_none() || entry.meta.torrent.is_some()),
            sync_every: self.config.save_interval,
            retry_delay: self.config.waits.retry,
            resume,
            dest: entry.rec.dest.clone(),
            only_reads,
            ready: ready.map(|kept| kept.ready),
        };
        self.next_generation += 1;

        let generation = job.generation;
        let answers_before = self.row_facts.net.answers();
        let task = job.spawn();
        if let Some(entry) = self.jobs.get_mut(&id) {
            entry.meter = SpeedMeter::new();
            entry.run = Some(Run {
                generation,
                task,
                phase: Phase::Probing,
                pause_requested: false,
                is_reading: only_reads,
            });
            entry.row.answers_before = answers_before;
            entry.asked = ask;
            entry.meta.looked_for = None;
            if goes_on {
                // It was told and saved so, and has not stopped since.
                entry.rec.state = JobState::Probing;
            }
        }
        self.set_state(id, JobState::Probing).await;
    }

    /// The job's own selector, or the app's.
    pub(super) fn selector_of(&self, entry: &Entry) -> Result<Arc<Selector>, Failure> {
        match &entry.meta.selector {
            None => Ok(self.media.default_selector()),
            // It was checked when it was given; one from another version of
            // the app may not read here.
            Some(text) => Selector::parse(text)
                .map(Arc::new)
                .map_err(|e| Failure::new(FailureKind::Other, e.to_string())),
        }
    }

    // ---- messages from download tasks -------------------------------------

    pub(super) async fn internal(&mut self, msg: Internal) {
        match msg {
            Internal::Decided {
                id,
                generation,
                decided,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.decided(id, decided).await;
                }
            }
            Internal::Learned {
                id,
                generation,
                facts,
            } => {
                if self.run_mut(id, generation).is_some() {
                    if self.was_answered(id) {
                        self.has_answered(id);
                    }
                    self.learned(id, facts).await;
                }
            }
            Internal::Offered {
                id,
                generation,
                offer,
                list_len,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.offered(id, offer, list_len).await;
                }
            }
            Internal::Read {
                id,
                generation,
                names,
                total,
                ready,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.has_read(id, names, total, ready).await;
                }
            }
            Internal::List {
                id,
                generation,
                list,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.listed(id, *list).await;
                }
            }
            Internal::ChoiceGone {
                id,
                generation,
                failure,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.ask_again(id);
                    self.finished(id, Err(failure.into())).await;
                }
            }
            Internal::NeedDest {
                id,
                generation,
                total,
                has_parts,
                names,
                kept,
                reply,
            } => {
                let is_known = total.is_some() && self.run_mut(id, generation).is_some();
                if is_known && self.was_answered(id) {
                    self.has_answered(id);
                }
                let given = self.assign_dest(id, generation, total, names, kept).await;
                if given.is_some() {
                    self.drop_other_form(id, has_parts).await;
                }
                let _ = reply.send(given);
            }
            Internal::DestTaken {
                id,
                generation,
                is_in_use,
                reply,
            } => {
                let dest = self.other_dest(id, generation, is_in_use).await;
                let _ = reply.send(dest);
            }
            Internal::Started {
                id,
                generation,
                control,
            } => {
                let stopping = self.shutdown.is_some() || self.is_out_of_time(id);
                let is_kept = (self.jobs.get(&id)).is_some_and(|entry| entry.removing.is_none());
                if !is_kept {
                    control.cancel();
                }
                let Some(run) = self.run_mut(id, generation) else {
                    // Stale run: make sure it stops.
                    control.pause();
                    return;
                };
                // A pause, a shutdown or the end of the time for downloads
                // that came while the engine was being started had no control
                // to signal yet.
                if run.pause_requested || stopping {
                    control.pause();
                }
                run.phase = Phase::Downloading(control);
                if let Some(entry) = self.jobs.get_mut(&id) {
                    entry.row.begins(entry.rec.downloaded);
                }
                // From now on it is known how much room it wants.
                self.row_facts.disks.look_soon();
            }
            Internal::Finished {
                id,
                generation,
                result,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.finished(id, result).await;
                }
            }
            Internal::CannotOffer {
                id,
                offer,
                failure,
                was_answered,
                done,
            } => {
                self.cannot_offer(id, &offer, failure, was_answered).await;
                self.settle();
                drop(done);
            }
            Internal::Torrent(event) => self.torrent_event(event).await,
            Internal::Answered => self.row_facts.network.answered(),
            Internal::Fresh(judged) => self.judged(judged).await,
            Internal::Tried(tried) => self.tried(tried).await,
            Internal::Crashed { id, generation } => {
                let Some(run) = self.run_mut(id, generation) else {
                    return;
                };
                // The engine has a task of its own, which outlives the
                // job's: stop it, or it would go on writing the file of a
                // job that has failed.
                if let Phase::Downloading(control) = &run.phase {
                    control.pause();
                }
                let crashed = Failure::new(FailureKind::Internal, CRASHED);
                self.finished(id, Err(crashed.into())).await;
            }
        }
    }

    /// Keeps which of its links a job goes for.
    async fn decided(&mut self, id: JobId, decided: Decided) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        if caught::keep(&mut entry.meta, decided) {
            self.save_meta(id).await;
            self.announce(id);
        }
    }

    /// Keeps what a page told about a job and shows it to the UIs.
    async fn learned(&mut self, id: JobId, facts: Facts) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let before = entry.meta.clone();
        let meta = &mut entry.meta;
        meta.site = Some(facts.site);
        // A page that says less than it did last time takes nothing back.
        meta.title = facts.title.or(meta.title.take());
        // Many sites make a new link for the same picture each time. The one
        // whose picture is here stays, or it would not be found again at the
        // next start.
        if entry.row.picture.is_none() {
            meta.thumbnail = facts.thumbnail.or(meta.thumbnail.take());
        }
        meta.duration_ms = facts.duration_ms.or(meta.duration_ms);
        // The first choice stays for the life of the job; the task was told
        // to take it again, so this is the same format.
        meta.format = facts.format.or(meta.format.take());
        // As the page is now: one that could not be had last time may be
        // there again.
        meta.left_out = facts.left_out;
        let is_new = *meta != before;
        let has_size = entry.expected_size != facts.size;
        entry.expected_size = facts.size;
        if is_new {
            // The format says what the file will be.
            let name = expected_name(&entry.rec, &entry.meta);
            entry.replace &= !sort(&self.timetable, &entry.meta, &mut entry.rec, &name);
            self.save_meta(id).await;
        }
        if self.find_picture(id, true) || is_new || has_size {
            self.announce(id);
        }
    }

    /// The run has ended with a choice for the user: the job waits, out of
    /// the queue, until [`Actor::choose`].
    async fn offered(&mut self, id: JobId, offer: Offer, list_len: Option<usize>) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.run = None;
        entry.offer = offer;
        entry.meta.list_len = list_len;
        entry.meta.awaiting_choice = true;
        // An earlier run may have picked one, when nobody was to be asked.
        entry.meta.format = None;
        // Whoever chooses wants to know whether it fits.
        self.row_facts.disks.look_soon();
        entry.meta.found_name = None;
        // The mark first: a job that is saved as under way with the mark on
        // it loads as waiting.
        self.save_meta(id).await;
        self.set_state(id, JobState::Paused).await;
        self.schedule().await;
        self.check_shutdown().await;
    }

    /// There is nothing to choose from any more, and the job fails like one
    /// whose page can't be read the first time: also in that it waits for the
    /// network if there is none. The next try asks again.
    async fn cannot_offer(
        &mut self,
        id: JobId,
        offer: &Offer,
        failure: Failure,
        was_answered: bool,
    ) {
        let entry = self.jobs.get(&id).filter(|e| e.removing.is_none());
        // The user may have chosen in the meantime.
        if entry.is_some_and(|e| e.awaits_choice() && e.offer.is(offer)) {
            self.fail_waiting(id, failure, was_answered).await;
        }
    }

    /// The same where whoever was to ask the user has found that out.
    pub(super) async fn give_up(&mut self, id: JobId, why: Failure) -> Result<(), CoreError> {
        if !self.visible_mut(id)?.awaits_choice() {
            return Err(super::jobs::NOT_WAITING);
        }
        // The words come from outside, and are saved and shown like others.
        let failure = Failure::new(why.kind, why.message).with(why.facts);
        self.fail_waiting(id, failure, false).await;
        Ok(())
    }

    /// Fails a job that waits for a choice.
    async fn fail_waiting(&mut self, id: JobId, failure: Failure, was_answered: bool) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        info!(%id, kind = ?failure.kind, "nothing to choose from any more: {failure}");
        entry.offer = Offer::default();
        entry.meta.awaiting_choice = false;
        entry.meta.list_len = None;
        self.judge_failure(id, &failure, was_answered, false);
        self.fail(id, failure).await;
        self.note_no_network().await;
    }

    /// What the user chose cannot be had, and nothing was downloaded yet:
    /// the next try asks again instead of failing the same way for ever.
    pub(super) fn ask_again(&mut self, id: JobId) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.meta.ask = true;
        entry.meta.ask_as_set = false;
        entry.meta.chosen = false;
        if entry.meta.items.take().is_some() {
            return;
        }
        if entry.meta.format.take().is_none() {
            // They chose with a selector, which is no suggestion any more.
            entry.meta.selector = None;
        }
    }

    async fn assign_dest(
        &mut self,
        id: JobId,
        generation: u64,
        total: Option<u64>,
        names: Vec<String>,
        kept: Option<Kept>,
    ) -> Option<Given> {
        if self.shutdown.is_some() {
            return None;
        }
        let entry = self.jobs.get(&id)?;
        let run = entry.run.as_ref().filter(|r| r.generation == generation)?;
        if !matches!(run.phase, Phase::Probing) {
            return None;
        }
        let entry = self.jobs.get_mut(&id)?;
        let own = entry.rec.filename.clone();
        let name = first_good(own.into_iter().chain(names.iter().cloned()));
        if sort(&self.timetable, &entry.meta, &mut entry.rec, &name) {
            // The leave to replace a file was for the other folder.
            entry.replace = false;
        }
        if self.is_out_of_time(id) {
            self.put_back(id, name).await;
            return None;
        }
        let entry = self.jobs.get(&id)?;
        let reserved = self.reserve_place(entry, names, kept);
        let (wanted, given, made) = match reserved {
            Ok(reserved) => reserved,
            Err(failure) => {
                self.finished(id, Err(failure.into())).await;
                return None;
            }
        };

        let entry = self.jobs.get_mut(&id)?;
        let place = &given.place;
        let name = place.dest.file_name();
        entry.rec.filename = Some(name.unwrap_or_default().to_string_lossy().into_owned());
        entry.note_wanted(&wanted, &place.dest);
        entry.meta.made_folders.splice(..0, made);
        entry.rec.dest = Some(place.dest.clone());
        entry.replace = place.replace;
        entry.to_release = None;
        entry.meta.released = false;
        entry.meta.away = false;
        entry.meta.part = FileId::at(&part_path(&place.dest));
        entry.meta.part_was = None;
        entry.meta.home = HomeId::of(&place.dest);
        entry.home = Home::of(&place.dest);
        entry.meta.found_name = None;
        if total.is_some() {
            entry.rec.total = total;
        }
        if let Some(run) = &mut entry.run {
            run.phase = Phase::Starting;
        }
        self.save(id, Part::Destination).await;
        // After the file is there: until this is written, the next start
        // takes the file for somebody else's and leaves it alone.
        self.save_meta(id).await;
        self.set_state(id, JobState::Downloading).await;
        Some(given)
    }

    /// A page can have a file in one piece today and the same format as a
    /// stream tomorrow. What the job has of the one is no use for the other,
    /// and goes before the run begins to write: `has_parts` says what that
    /// makes.
    async fn drop_other_form(&mut self, id: JobId, has_parts: bool) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let Some(dest) = entry.rec.dest.clone() else {
            return;
        };
        let saved = entry
            .rec
            .resume
            .as_deref()
            .and_then(|s| Saved::read(s).ok());
        let is_other = match &saved {
            Some(Saved::File(_)) => has_parts,
            Some(Saved::Parts(_)) => !has_parts,
            None => false,
        };
        if is_other {
            entry.rec.downloaded = 0;
            entry.rec.resume = None;
            entry.rec.total = entry.rec.total.filter(|_| !has_parts);
            entry.read_saved();
            self.save(id, Part::Progress).await;
        }
        if has_parts {
            // It is the job's own (`Entry::may_use`), and from here on it only
            // keeps the name.
            let part = part_path(&dest);
            if !is_empty_file(&part)
                && let Err(e) = std::fs::File::create(&part)
            {
                warn!(%id, "couldn't empty {}: {e}", part.display());
            }
        } else {
            remove_work_folder(work_path(&dest, id)).await;
        }
    }

    /// Reserves the place the job has already, or its first one, which is
    /// named after the first of `names` that is good for a file. Before it
    /// stands the place that was wanted, and after it what folders were made
    /// for the job's category.
    ///
    /// A job whose disk is not connected gets none, whatever is in its place:
    /// see [`DiskProblem::Away`].
    fn reserve_place(
        &self,
        entry: &Entry,
        names: Vec<String>,
        kept: Option<Kept>,
    ) -> Result<(PathBuf, Given, Vec<MadeFolder>), Failure> {
        let rec = &entry.rec;
        // Before anything is made there.
        let own = rec.dest.as_deref();
        if let Some(dest) = own.filter(|dest| entry.waits_for_folder(dest, kept)) {
            let folder = dest.parent().unwrap_or(dest).display();
            let reason = format!(
                "the folder {folder} is gone, or another one is in its place; connect its disk \
                 again, or remove the download to start over"
            );
            return Err(Failure::disk(DiskProblem::Away, reason));
        }
        let folder = own.map_or(Some(&*rec.dir), Path::parent);
        let failed = |what: &Path, e: &io::Error| {
            let reason = format!("couldn't create {}: {e}", what.display());
            Failure::disk(e.into(), reason)
        };
        let mut made = Vec::new();
        if let Some(folder) = folder {
            let downloads = entry.meta.sort_in.as_deref();
            let missing = downloads.map(|downloads| MadeFolder::missing(folder, downloads));
            std::fs::create_dir_all(folder).map_err(|e| failed(folder, &e))?;
            made = MadeFolder::of(missing.unwrap_or_default());
        }
        let others = self.dests_of_others(rec.id, entry.replace);
        let (wanted, place) = match &rec.dest {
            // Resuming: keep the file we started. It is there, or was
            // deleted, or was given back to be made again.
            Some(dest) => {
                let may_use = entry.may_use(dest, kept);
                let place = match reserve_again(dest) {
                    // Another download has got the name in the meantime.
                    Ok(false) if !may_use => next_dest(dest, &others),
                    Ok(_) => Ok(Place {
                        dest: dest.clone(),
                        replace: entry.replace,
                    }),
                    Err(e) => Err(e),
                };
                (dest.clone(), place)
            }
            None => {
                let name = first_good(rec.filename.clone().into_iter().chain(names));
                let place = reserve_dest(&rec.dir, &name, &others, entry.replace);
                (rec.dir.join(name), place)
            }
        };
        match place {
            Ok(place) => {
                let is_there = rec.dest.as_ref() == Some(&place.dest);
                let part = part_path(&place.dest);
                let given = Given {
                    goes_on: is_there && kept.is_some_and(|kept| kept.is_at(&part)),
                    place,
                };
                Ok((wanted, given, made))
            }
            Err(e) => {
                MadeFolder::remove(made);
                Err(failed(&part_path(&wanted), &e))
            }
        }
    }

    /// Another place for a file whose own was taken while it was downloaded, or
    /// as that began, by whoever writes to the partial file (`is_in_use`).
    /// `None` for a job that is to stop anyway.
    async fn other_dest(
        &mut self,
        id: JobId,
        generation: u64,
        is_in_use: bool,
    ) -> Result<Option<Place>, Failure> {
        if self.shutdown.is_some() || self.run_mut(id, generation).is_none() {
            return Ok(None);
        }
        let entry = self.jobs.get(&id).filter(|e| e.removing.is_none());
        let Some(old) = entry.and_then(|e| e.rec.dest.clone()) else {
            return Ok(None);
        };
        let place = next_dest(&old, &self.dests_of_others(id, false)).map_err(|e| {
            let reason = format!("couldn't find another name for {}: {e}", old.display());
            Failure::disk((&e).into(), reason)
        })?;
        let (wanted, old) = (old.clone(), part_path(&old));
        let is_made = self.jobs.get(&id).is_some_and(|e| e.has_made(&old));
        self.moved(id, place.dest.clone()).await;
        if let Some(entry) = self.jobs.get_mut(&id) {
            entry.replace = place.replace;
            entry.note_wanted(&wanted, &place.dest);
            entry.meta.part = FileId::at(&part_path(&place.dest));
        }
        self.save_meta(id).await;
        if is_in_use {
            // What there is of the download is in the other file, and that is
            // left to whoever writes to it, for good. The job may have made it,
            // but does not delete it later either: one that nobody has locked
            // then can be a paused download, with more in it than this job ever
            // had. So it stays if the other download is removed, since that has
            // not made it. A file too many is better than one that is lost.
            if let Some(entry) = self.jobs.get_mut(&id) {
                entry.rec.downloaded = 0;
                entry.rec.resume = None;
                entry.read_saved();
            }
            self.save(id, Part::Progress).await;
        } else if is_made {
            remove_if_empty(&old);
        }
        Ok(Some(place))
    }

    /// The places of all jobs but this one. For a job that is to `replace`
    /// what is there, only of those that are going to put a file there.
    pub(super) fn dests_of_others(&self, id: JobId, replace: bool) -> Vec<&Path> {
        self.jobs
            .values()
            .filter(|e| e.rec.id != id)
            .filter(|e| !(replace && e.rec.state == JobState::Completed))
            .filter_map(|e| e.rec.dest.as_deref())
            .collect()
    }

    /// The job's file is, or will be, at `dest` and not where it was to be.
    async fn moved(&mut self, id: JobId, dest: PathBuf) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let name = dest.file_name().map(|n| n.to_string_lossy().into_owned());
        entry.rec.filename = name.or(entry.rec.filename.take());
        entry.rec.dest = Some(dest);
        self.save(id, Part::Destination).await;
        self.announce(id);
    }

    pub(super) async fn finished(&mut self, id: JobId, result: Result<Ended, RunFailure>) {
        self.row_facts.disks.look_soon();
        self.judge_end(id, &result);
        if let Ok(Ended::Completed { path, .. }) = &result
            && let Some(entry) = self.jobs.get(&id)
            && let Some(dest) = entry.rec.dest.clone()
        {
            let has_parts = matches!(
                &entry.run,
                Some(Run { phase: Phase::Downloading(control), .. }) if control.has_parts()
            );
            let is_made = entry.has_made(&part_path(&dest));
            if dest != *path {
                self.moved(id, path.clone()).await;
            }
            // The engine makes the partial file the finished one. Of parts
            // it has only kept the name, and the file has that by now.
            let part = part_path(&dest);
            if has_parts && is_made {
                remove_file_quietly(&part);
            } else if has_parts {
                remove_if_empty(&part);
            }
        }
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let Some(run) = entry.run.take() else {
            return;
        };
        let home = entry.home.take();

        let data = result.as_ref().err().map_or(Data::Kept, |e| e.data);
        if let Some(delete_files) = entry.removing {
            if data == Data::Gone {
                let part = entry.rec.dest.as_deref().map(part_path);
                entry.meta.released |= !part.is_some_and(|part| entry.has_made(&part));
            }
            if let Phase::Downloading(control) = &run.phase {
                entry.rec.resume = control.saved().and_then(|saved| saved.to_json());
            }
            // The file may have been finished before the pause that the
            // removal sent could stop it.
            let completed = matches!(result, Ok(Ended::Completed { .. }));
            self.purge(id, delete_files, completed).await;
        } else {
            // The run may have found the size since the last save.
            let total = match &run.phase {
                Phase::Downloading(control) => control.progress().total,
                Phase::Probing | Phase::Starting => None,
            }
            .or(entry.rec.total);
            // Also of one that has ended with nothing, because the disk has no
            // room for it.
            let is_estimated = match &run.phase {
                Phase::Downloading(control) => control.saved().is_some_and(|s| s.is_estimated()),
                Phase::Probing | Phase::Starting => false,
            };
            // `None`: what was saved before still counts.
            let (update, end) = match result {
                Ok(Ended::Completed { bytes, .. }) => {
                    // Kept for as long as there is a work folder: see
                    // `drop_work`.
                    let parts = match &run.phase {
                        Phase::Downloading(control) => control.saved(),
                        Phase::Probing | Phase::Starting => None,
                    }
                    .filter(|saved| matches!(saved, Saved::Parts(_)));
                    let update = ProgressUpdate {
                        total: Some(bytes),
                        downloaded: bytes,
                        resume: parts.and_then(|saved| saved.to_json()),
                    };
                    (Some(update), Ok(JobState::Completed))
                }
                Ok(Ended::Paused(saved)) => {
                    // Stopped by a shutdown, or by a pause the user has
                    // taken back since: it goes on when it can.
                    let next = if run.pause_requested {
                        JobState::Paused
                    } else {
                        JobState::Queued
                    };
                    (Some(resume_update(total, saved.as_ref())), Ok(next))
                }
                Err(e) => {
                    info!(%id, kind = ?e.failure.kind, "download failed: {}", e.failure);
                    let update = match &run.phase {
                        // The engine has no state when it could not even
                        // open the partial file (a disk that is read-only
                        // for the moment): as below. If it did write one
                        // without ranges, the lengths tell it so next time.
                        Phase::Downloading(control) => control
                            .saved()
                            .map(|saved| resume_update(total, Some(&saved))),
                        // The run failed before the engine started (the
                        // link, the site or the network): the partial file
                        // was not touched, so what an earlier run saved
                        // still describes it. Erasing it here would make
                        // the next attempt start from zero.
                        Phase::Probing | Phase::Starting => None,
                    };
                    (update, Err(e))
                }
            };
            let mut update = update.unwrap_or_else(|| ProgressUpdate {
                total,
                downloaded: entry.rec.downloaded,
                resume: entry.rec.resume.clone(),
            });
            let part = entry.rec.dest.as_deref().map(part_path);
            if let Some(part) = part.filter(|part| entry.has_made(part)) {
                entry.meta.part_was = FileMark::at(&part);
            }
            let left = (end != Ok(JobState::Completed))
                .then(|| Left::after(entry, update.resume.as_deref(), data, home.as_ref()));
            // Nobody may be told that there is something to go on from when
            // there is not.
            if let Some(left) = &left {
                match left.data {
                    OnDisk::There => {
                        update.downloaded = left.downloaded.unwrap_or(update.downloaded);
                    }
                    OnDisk::Gone => update = resume_update(total, None),
                    // The record of it stays: the folder may be back at the
                    // next try, with its disk. See `Entry::out_of_reach`.
                    OnDisk::Away => update.downloaded = 0,
                }
            }
            entry.rec.total = update.total;
            entry.rec.downloaded = update.downloaded;
            entry.rec.resume = update.resume;
            entry.read_saved();
            entry.is_estimated |= is_estimated;
            entry.meta.away = (left.as_ref()).is_some_and(|left| left.data == OnDisk::Away);
            if end == Ok(JobState::Completed) {
                entry.meta.part = None;
                entry.meta.part_was = None;
                entry.meta.home = None;
                entry.meta.file = entry.rec.dest.as_deref().and_then(FileMark::at);
            }
            // Of parts that were left by an earlier run, when this one ended
            // before it had anything to do with them.
            let useless = entry.rec.dest.clone().filter(|_| data == Data::Useless);
            self.save(id, Part::Progress).await;
            // Before the state: a complete job without the mark is taken for
            // one from before there was any.
            self.save_meta(id).await;
            if let Some(dest) = useless {
                remove_work_folder(work_path(&dest, id)).await;
            }
            if let Some(left) = left
                && left.data != OnDisk::Away
            {
                self.release(id, left.is_ours).await;
            }
            match end {
                Ok(state) => {
                    let is_complete = state == JobState::Completed;
                    self.set_state(id, state).await;
                    if is_complete {
                        self.follow(id).await;
                    }
                }
                Err(failure) => self.fail(id, failure).await,
            }
        }

        // Before anybody asks whether everything has finished.
        self.note_no_network().await;
        self.schedule().await;
        self.check_shutdown().await;
    }

    /// Gives the name of a job that has stopped back, if there is nothing in
    /// its partial file: the next run reserves a name again. The file that
    /// kept it goes, so nothing is left lying about for a job that may never
    /// run again. One that is not the job's (`is_ours`) stays.
    async fn release(&mut self, id: JobId, is_ours: bool) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.to_release = None;
        let Some(part) = entry.rec.dest.as_deref().map(part_path) else {
            return;
        };
        let is_in_use = entry.rec.downloaded > 0 && !is_empty_file(&part);
        if entry.meta.released || (is_ours && is_in_use) {
            return;
        }
        // The mark first. If the app were cut off before it was saved, and
        // another download took the name, the next run would write into that
        // one's file.
        entry.meta.released = true;
        let made = entry.meta.part;
        self.save_meta(id).await;
        if self.unsaved.has(id, Part::Meta) {
            if let Some(entry) = self.jobs.get_mut(&id) {
                entry.meta.released = false;
                // This is what is to be saved later, and then it is tried
                // again.
                entry.rec.meta = entry.meta.to_json();
                entry.to_release = Some(is_ours);
            }
            return;
        }
        if is_ours && !is_other_part(made, &part) {
            remove_file_quietly(&part);
        }
        self.leave_folders(id).await;
    }

    /// Takes away the folders that were made for a job that has nothing in them
    /// any more. The next run makes them again.
    async fn leave_folders(&mut self, id: JobId) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let made = std::mem::take(&mut entry.meta.made_folders);
        if made.is_empty() {
            return;
        }
        let count = made.len();
        entry.meta.made_folders = MadeFolder::remove(made);
        if entry.meta.made_folders.len() < count {
            self.save_meta(id).await;
        }
    }

    /// Gives back the names that [`Actor::release`] could not, now that the
    /// database takes what it is told. Not that of a job that runs: it may be
    /// about to take the name again.
    pub(super) async fn release_the_rest(&mut self) {
        let is_ready = |(id, entry): (&JobId, &Entry)| {
            let is_ours = entry.to_release.filter(|_| entry.run.is_none())?;
            (!self.unsaved.has(*id, Part::Meta)).then_some((*id, is_ours))
        };
        let ready: Vec<_> = self.jobs.iter().filter_map(is_ready).collect();
        for (id, is_ours) in ready {
            self.release(id, is_ours).await;
        }
    }
}
