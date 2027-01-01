//! What the user does to one job: add, pause, resume, remove.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use allmedia_engine::sanitize_filename;
use allmedia_net::Url;
use allmedia_store::{JobId, JobRecord, JobState};
use tokio::{task::JoinSet, time::Instant};
use tracing::{info, warn};

use super::{
    Actor, EVENTS_PER_TICK, Entry, Phase,
    expand::News,
    save::Part,
    timetable::{expected_name, sort, sort_in},
};
use crate::{
    Ask, Batch, Choice, CoreError, CoreEvent, FailureFacts, FailureKind, Removed,
    caught::{self, Caught},
    choice::{Offer, Offering},
    fresh::Found,
    list::checked,
    media::parse_selector,
    meta::JobMeta,
    naming::{is_empty_file, part_path, work_path},
    pick::{Offered, ids_alone},
    saved::{FileMark, Finished, MadeFolder, Saved},
    torrents::asked::Adding,
};

/// The answer to a question about the choice of a job that has none open.
pub(super) const NOT_WAITING: CoreError =
    CoreError::NotAllowed("this download isn't waiting for a choice");

/// How long the other jobs wait for the files of a removed one to go.
pub(super) const REMOVAL: Duration = Duration::from_secs(2);

/// How long a start waits to hear which jobs have their file already.
const LOOKS: Duration = Duration::from_secs(5);

impl Actor {
    pub(super) async fn add(&mut self, adding: impl Into<Adding>) -> Result<JobId, CoreError> {
        let added = self.add_one(adding.into(), None, true).await;
        if added.is_ok() {
            self.note_more_to_do();
        }
        self.schedule().await;
        added
    }

    /// Links that belong together, in one batch.
    ///
    /// `found` are the jobs that wait for one of them, by its place.
    pub(super) async fn add_many(&mut self, requests: Vec<Adding>, found: &Found) -> Batch {
        let number = self.next_batch;
        // So many events at once would push others out of the channel.
        let is_few = requests.len() <= EVENTS_PER_TICK;
        let mut jobs = Vec::with_capacity(requests.len());
        let mut go_on = Vec::new();
        for (index, request) in requests.into_iter().enumerate() {
            if let Some(waiting) = found.get(&index)
                && let Some(id) = self.one_goes_on(waiting, &request.request).await
            {
                jobs.push(Ok(id));
                go_on.push(id);
                continue;
            }
            jobs.push(self.add_one(request, Some(number), is_few).await);
        }
        if jobs.iter().any(Result::is_ok) {
            self.next_batch = number.saturating_add(1);
            self.note_more_to_do();
        }
        self.schedule().await;
        Batch {
            number,
            jobs,
            go_on,
        }
    }

    /// The caller calls `schedule()` when all are added. Unless they are to
    /// be told `at_once`, the UIs hear of this one when its turn comes.
    async fn add_one(
        &mut self,
        adding: Adding,
        batch: Option<u64>,
        at_once: bool,
    ) -> Result<JobId, CoreError> {
        let req = adding.request;
        let queue = self.queues.wanted(req.queue)?;
        if let Some(asked) = adding.torrent? {
            let (mut rec, meta) = self.torrent_job(req, &asked, batch)?;
            rec.queue = queue;
            self.keep_torrent(rec.id, asked).await;
            return self.enlist(rec, meta, false, at_once).await;
        }
        let url = parse_link(&req.url)?;
        let mut meta = JobMeta {
            batch,
            ..JobMeta::default()
        };
        if let Some(selector) = req.format.as_deref().map(str::trim)
            && !selector.is_empty()
        {
            parse_selector(selector)?;
            meta.selector = Some(selector.to_owned());
        }
        meta.ask = req.ask == Ask::Always;
        meta.ask_as_set = req.ask == Ask::AsSet;
        meta.no_expand = !req.expand;
        let page = req.page.as_ref();
        let downloads = self.preferences.folder();
        if req.dir.is_none() {
            meta.sort_in = sort_in(&self.timetable, downloads);
        }
        meta.keep_torrent_file = !req.open_torrent;
        let mut rec = JobRecord::new(
            url.as_str(),
            req.dir.unwrap_or_else(|| downloads.to_owned()),
        );
        rec.queue = queue;
        rec.headers = req.headers;
        rec.filename = req
            .filename
            .as_deref()
            .map(sanitize_filename)
            .filter(|f| !f.is_empty())
            .and_then(|name| caught::wish(page, &url, name));
        meta.caught = req.page.and_then(Caught::new);
        let replace = req.replace && rec.filename.is_some() && rec.filename == req.filename;
        rec.connections = self.preferences.connections();
        if req.paused {
            rec.state = JobState::Paused;
        }
        let name = expected_name(&rec, &meta);
        sort(&self.timetable, &meta, &mut rec, &name);
        rec.meta = meta.to_json();
        self.enlist(rec, meta, replace, at_once).await
    }

    /// Puts a new job at the end of the list.
    async fn enlist(
        &mut self,
        rec: JobRecord,
        meta: JobMeta,
        replace: bool,
        at_once: bool,
    ) -> Result<JobId, CoreError> {
        self.store.insert_job(rec.clone()).await?;

        let id = rec.id;
        self.order.push(id);
        let mut entry = Entry::new(rec, meta);
        entry.replace = replace;
        entry.is_told = at_once;
        self.jobs.insert(id, entry);
        if !at_once {
            self.news.push_back(News::Added(id));
        } else if let Some(v) = self.view_to_send(id) {
            self.emit(CoreEvent::Added(v));
        }
        self.look_for_network_of(id);
        Ok(id)
    }

    /// Pausing a job that is still probing frees its queue slot. The caller
    /// calls `schedule()` when it is done, not this function: `pause_all`
    /// would otherwise start the next queued job only to pause it.
    pub(super) async fn pause(&mut self, id: JobId) -> Result<(), CoreError> {
        if self.is_torrent(id) {
            return self.pause_torrent(id).await;
        }
        let entry = self.visible_mut(id)?;
        if entry.waits_for_network() {
            self.forget_start_now(id).await;
            self.end_wait(id, JobState::Paused).await;
            return Ok(());
        }
        if !entry.rec.state.can_pause() {
            return Err(CoreError::NotAllowed("this download can't be paused now"));
        }
        self.forget_start_now(id).await;
        let entry = self.visible_mut(id)?;
        match &mut entry.run {
            None => self.set_state(id, JobState::Paused).await,
            Some(run) => match &run.phase {
                Phase::Probing => {
                    run.task.abort();
                    entry.run = None;
                    self.set_state(id, JobState::Paused).await;
                }
                // The task reports `Finished` once the download has stopped and
                // flushed; the state changes then.
                Phase::Starting => run.pause_requested = true,
                Phase::Downloading(control) => {
                    run.pause_requested = true;
                    control.pause();
                }
            },
        }
        Ok(())
    }

    pub(super) async fn resume(&mut self, id: JobId) -> Result<(), CoreError> {
        if let Some(resumed) = self.resume_torrent(id).await {
            return resumed;
        }
        let entry = self.visible_mut(id)?;
        if let Some(run) = entry.run.as_mut().filter(|r| r.pause_requested) {
            // The pause has not come through yet. The download may be past
            // the point where it can be called off, so it stops and then
            // goes back in the queue (see `finished`).
            run.pause_requested = false;
            return Ok(());
        }
        if entry.awaits_choice() {
            return Err(CoreError::NotAllowed(match entry.meta.list_len {
                Some(_) => "choose which items to download first",
                None => "choose a quality for this download first",
            }));
        }
        if !entry.rec.state.can_resume() || entry.run.is_some() {
            return Err(CoreError::NotAllowed("this download isn't paused"));
        }
        // A new try: the last failure is history.
        let failure = entry.meta.failure.take();
        entry.meta.facts = FailureFacts::default();
        entry.meta.waits_for_network = false;
        entry.row.was_sent_on = false;
        // In a stopped queue it waits like the others from now on.
        entry.is_to_end = false;
        if failure == Some(FailureKind::NeedsFfmpeg) {
            self.look_for_ffmpeg();
        }
        self.save_meta(id).await;
        self.set_state(id, JobState::Queued).await;
        self.look_for_network_of(id);
        Ok(())
    }

    /// Takes the user's choice for a job that waits for it and puts the job
    /// in the queue. What cannot be downloaded is refused where that is
    /// known already, and the job goes on waiting.
    pub(super) async fn choose(&mut self, id: JobId, choice: Choice) -> Result<(), CoreError> {
        if self.is_torrent(id) {
            return self.choose_files(id, choice).await;
        }
        let tools = self.media.tools().clone();
        let entry = self.visible_mut(id)?;
        if !entry.awaits_choice() {
            return Err(NOT_WAITING);
        }
        let seen = entry.offer.last_seen();
        // The length of the list, if it is one.
        let list_len = match &seen {
            Some(Offering::List(list)) => Some(list.entries.len()),
            Some(Offering::Media { .. } | Offering::File(_)) => None,
            None => entry.meta.list_len,
        };
        // Without either of these the choice is checked when the job runs.
        let offered = match (&seen, tools.kit_now()) {
            (Some(Offering::Media { info, playlists }), Some(kit)) => {
                Some(Offered::new(info, kit, playlists))
            }
            _ => None,
        };
        // What the file will be, as far as that is known.
        let mut taken = None;
        match choice {
            Choice::Items { items, selector } => {
                let Some(count) = list_len else {
                    return Err(CoreError::NotAllowed("this download isn't a list of items"));
                };
                let selector = selector.map(|text| text.trim().to_owned());
                if let Some(text) = &selector {
                    parse_selector(text)?;
                }
                if let Some(Offering::List(list)) = &seen {
                    return self.choose_items(id, list, items, selector).await;
                }
                entry.meta.items = Some(checked(items, count)?);
                entry.meta.selector = selector.or(entry.meta.selector.take());
            }
            _ if list_len.is_some() => {
                return Err(CoreError::NotAllowed(
                    "this is a list: choose which of its items to download",
                ));
            }
            Choice::Torrent { .. } => {
                return Err(CoreError::NotAllowed("this download isn't a torrent"));
            }
            Choice::Selector(text) => {
                let selector = parse_selector(text.trim())?;
                if let Some(offered) = offered {
                    let pick = offered.pick(&selector).map_err(CoreError::Failed)?;
                    taken = Some(pick.summary());
                }
                entry.meta.selector = Some(text.trim().to_owned());
            }
            Choice::Formats(ids) => {
                let picked = match offered {
                    Some(offered) => offered.chosen(ids)?,
                    None => ids_alone(ids)?,
                };
                entry.meta.format = Some(picked.clone());
                taken = Some(picked);
            }
        }
        entry.meta.ask = false;
        entry.meta.ask_as_set = false;
        entry.meta.awaiting_choice = false;
        entry.meta.chosen = true;
        entry.offer = Offer::default();
        if let (Some(entry), Some(taken)) = (self.jobs.get_mut(&id), taken) {
            // Where the user was told that it goes ([`Actor::goes_to`]).
            let name = expected_name(&entry.rec, &entry.meta.with_format(Some(taken)));
            entry.replace &= !sort(&self.timetable, &entry.meta, &mut entry.rec, &name);
        }
        self.save_meta(id).await;
        self.set_state(id, JobState::Queued).await;
        self.look_for_network_of(id);
        Ok(())
    }

    /// Another folder for a job that has nothing on disk yet.
    pub(super) async fn set_folder(&mut self, id: JobId, folder: PathBuf) -> Result<(), CoreError> {
        if !folder.is_absolute() {
            return Err(CoreError::InvalidFolder(folder));
        }
        let entry = self.visible_mut(id)?;
        if entry.rec.state == JobState::Completed {
            return Err(CoreError::NotAllowed(
                "this download is complete, and its file stays where it is",
            ));
        }
        if entry.has_begun() {
            return Err(CoreError::NotAllowed(
                "this download has begun, and stays in its folder",
            ));
        }
        let is_same = entry.folder() == folder;
        if is_same && entry.meta.sort_in.is_none() {
            return Ok(());
        }
        // An older place that is written late would undo this.
        if self.unsaved.has(id, Part::Destination) {
            return Err(CoreError::NotAllowed(
                "the download list can't be saved at the moment",
            ));
        }
        let entry = self.visible_mut(id)?;
        // The number it has here says nothing about the other folder.
        let name = (entry.meta.wanted_name.clone()).or(entry.rec.filename.clone());
        (self.store.set_folder(id, folder.clone(), name.clone())).await?;
        self.row_facts.disks.look_soon();
        let entry = self.visible_mut(id)?;
        entry.rec.dir = folder;
        entry.rec.filename = name;
        // The leave was for a file in the old folder. Nobody has said
        // anything about one that is in this.
        entry.replace &= is_same;
        // The user has chosen, so this no longer goes by the category.
        entry.meta.sort_in = None;
        let old = entry.rec.dest.take();
        if old.is_some() {
            entry.meta.released = false;
            entry.meta.wanted_name = None;
            entry.meta.part = None;
            entry.meta.part_was = None;
            entry.meta.home = None;
        }
        let had_parts = old.is_some() && entry.rec.resume.take().is_some();
        entry.read_saved();
        self.save_meta(id).await;
        if let Some(old) = old.filter(|_| had_parts) {
            self.save(id, Part::Progress).await;
            remove_work_folder(work_path(&old, id)).await;
        }
        self.announce(id);
        Ok(())
    }

    pub(super) async fn remove(
        &mut self,
        id: JobId,
        delete_files: bool,
    ) -> Result<Removed, CoreError> {
        self.visible_mut(id)?;
        self.row_facts.pictures.forget(id);
        if self.remove_torrent(id, delete_files).await {
            return Ok(Removed::default());
        }
        let entry = self.visible_mut(id)?;
        match &mut entry.run {
            None => {}
            Some(run) => match &run.phase {
                Phase::Probing => {
                    run.task.abort();
                    entry.run = None;
                }
                Phase::Starting | Phase::Downloading(_) => {
                    // Let the download stop and close its files first; the rest
                    // happens in `finished`.
                    if let Phase::Downloading(control) = &run.phase {
                        control.cancel();
                    }
                    run.pause_requested = true;
                    entry.removing = Some(delete_files);
                    self.emit(CoreEvent::Removed(id));
                    return Ok(Removed::default());
                }
            },
        }
        self.emit(CoreEvent::Removed(id));
        Ok(self.purge(id, delete_files, false).await)
    }

    /// Deletes a stopped job from memory, disk and the database. For a torrent
    /// this only begins, and `torrent_gone` is the end of it.
    ///
    /// `just_completed`: the run that ended a moment ago finished the file.
    /// The saved state doesn't say so, because a job that is being removed
    /// gets no further state.
    pub(super) async fn purge(
        &mut self,
        id: JobId,
        delete_files: bool,
        just_completed: bool,
    ) -> Removed {
        let mut removed = Removed::default();
        if self.is_torrent(id) {
            // It says itself what stays: see `answer_when_gone`.
            self.purge_torrent(id, delete_files).await;
            return removed;
        }
        let Some(entry) = self.jobs.remove(&id) else {
            return removed;
        };
        self.order.retain(|j| *j != id);
        if let Some(dest) = &entry.rec.dest {
            let work = work_path(dest, id);
            let is_complete = just_completed || entry.rec.state == JobState::Completed;
            let file = if just_completed {
                // Nobody has had it for longer than a moment.
                Some((dest.clone(), Finished::Own))
            } else if is_complete {
                let found = Finished::at(dest, entry.meta.file, entry.rec.total);
                Some((dest.clone(), found))
            } else {
                // It may have been finished without anybody hearing of it.
                let placed = allmedia_assemble::placed(&work, dest);
                let placed = tokio::time::timeout(REMOVAL, placed).await;
                placed.ok().flatten().map(|(file, bytes)| {
                    let found = Finished::at(&file, None, Some(bytes));
                    (file, found)
                })
            };
            // Partial data is useless without its record, so it always goes.
            // A job that is complete has none. Of a folder that was copied it
            // stays: there it can't be told from another download's.
            let part = part_path(dest);
            if !is_complete && entry.may_delete(&part).await {
                remove_file_quietly(&part);
            }
            remove_work_folder(work).await;
            match file.filter(|_| delete_files) {
                Some((file, Finished::Own)) => remove_file_quietly(&file),
                Some((file, Finished::Anothers)) => {
                    info!(%id, "{} is not the file that was downloaded: it stays", file.display());
                    removed.left = Some(file);
                }
                Some((_, Finished::Nothing)) | None => {}
            }
        }
        // Those with something in them are left to a job that has its file
        // there, and go with that.
        for folder in MadeFolder::remove(entry.meta.made_folders) {
            let is_in = |e: &&mut Entry| {
                let dest = e.rec.dest.as_deref().filter(|_| !e.meta.released);
                dest.is_some_and(|dest| folder.has(dest)) && e.meta.torrent.is_none()
            };
            if let Some(heir) = self.jobs.values_mut().find(is_in) {
                heir.meta.made_folders.push(folder);
                let heir = heir.rec.id;
                self.save_meta(heir).await;
            }
        }
        self.save(id, Part::Removal).await;
        removed
    }

    /// Completes the jobs whose file got its place right before the app was
    /// cut off, without that being saved. The note in the work folder tells.
    /// It is asked before anything else: the page the job came from may be
    /// gone by now, and the job is not in need of it.
    pub(super) async fn complete_placed(&mut self) {
        let mut looks = JoinSet::new();
        for (id, entry) in &self.jobs {
            if entry.rec.state != JobState::Completed
                && let Some(dest) = entry.rec.dest.clone()
            {
                let (id, work) = (*id, work_path(&dest, *id));
                looks.spawn(
                    async move { Some((id, allmedia_assemble::placed(&work, &dest).await?)) },
                );
            }
        }
        // A disk that does not answer must not keep the app from starting.
        let give_up = Instant::now() + LOOKS;
        while let Ok(Some(look)) = tokio::time::timeout_at(give_up, looks.join_next()).await {
            let Ok(Some((id, (file, bytes)))) = look else {
                continue;
            };
            let Some(entry) = self.jobs.get_mut(&id) else {
                continue;
            };
            info!(%id, "it was complete already");
            entry.meta.failure = None;
            entry.meta.facts = FailureFacts::default();
            entry.rec.filename = file.file_name().map(|n| n.to_string_lossy().into_owned());
            entry.meta.file = FileMark::at(&file);
            // It kept the name while there was no file yet.
            if let Some(dest) = entry.rec.dest.replace(file)
                && !entry.meta.released
            {
                remove_if_empty(&part_path(&dest));
            }
            entry.meta.part = None;
            entry.meta.part_was = None;
            entry.meta.home = None;
            entry.rec.total = Some(bytes);
            entry.rec.downloaded = bytes;
            // Says that there is a work folder: see `drop_work`. The app may
            // have been cut off before anything was saved here.
            entry.rec.resume.get_or_insert_with(|| "{}".into());
            self.save(id, Part::Destination).await;
            self.save(id, Part::Progress).await;
            self.save_meta(id).await;
            self.set_state(id, JobState::Completed).await;
        }
    }

    /// Brings what is saved about unfinished downloads of parts up to what
    /// their work folders hold. An app that is killed has saved nothing for a
    /// moment, or nothing at all yet, and everything that is said about the
    /// job goes by what is saved.
    pub(super) async fn recover_parts(&mut self) {
        let mut looks = JoinSet::new();
        for (id, entry) in &self.jobs {
            let stored = match entry.rec.resume.as_deref().map(Saved::read) {
                None => None,
                Some(Ok(Saved::Parts(record))) => Some(record),
                // One file, or nothing this version can read.
                Some(_) => continue,
            };
            if entry.rec.state != JobState::Completed
                && let Some(dest) = &entry.rec.dest
            {
                let (id, work) = (*id, work_path(dest, *id));
                looks.spawn_blocking(move || {
                    let there = work.is_dir();
                    let found = there.then(|| allmedia_assemble::recover(&work, stored));
                    Some((id, found.flatten()?))
                });
            }
        }
        // As in `complete_placed`.
        let give_up = Instant::now() + LOOKS;
        while let Ok(Some(look)) = tokio::time::timeout_at(give_up, looks.join_next()).await {
            let Ok(Some((id, record))) = look else {
                continue;
            };
            let Some(entry) = self.jobs.get_mut(&id) else {
                continue;
            };
            let total = record.total().map(|(total, _)| total);
            let saved = Saved::Parts(record);
            let has_none = entry.rec.resume.is_none() && saved.downloaded() == 0;
            let json = saved.to_json().filter(|_| !has_none);
            if json.is_none()
                || (json == entry.rec.resume && saved.downloaded() == entry.rec.downloaded)
            {
                continue;
            }
            info!(%id, bytes = saved.downloaded(), "found what the last run left");
            entry.rec.total = entry.rec.total.or(total);
            entry.rec.downloaded = saved.downloaded();
            entry.rec.resume = json;
            entry.read_saved();
            self.save(id, Part::Progress).await;
        }
    }

    /// Removes the work folder of a complete job, once the database knows
    /// that it is complete. If the app were cut off before that, what is in
    /// the folder tells the next start that the file is there. The record goes
    /// last, so a start of the app can make up for a removal that was cut off.
    pub(super) async fn drop_work(&mut self, id: JobId) {
        let Some(entry) = self.jobs.get(&id).filter(|e| e.has_leftovers()) else {
            return;
        };
        if self.unsaved.has(id, Part::State) {
            return;
        }
        if let Some(dest) = &entry.rec.dest {
            remove_work_folder(work_path(dest, id)).await;
        }
        if let Some(entry) = self.jobs.get_mut(&id) {
            entry.rec.resume = None;
        }
        self.save(id, Part::Progress).await;
    }
}

/// Links that lead to files, only not in a way the app can go yet. Any other
/// word before a colon is as likely to be the start of a sentence, or of a
/// password.
const NOT_YET: [&str; 4] = ["magnet", "ftp", "ftps", "sftp"];

/// A link the core can work with.
pub(crate) fn parse_link(text: &str) -> Result<Url, CoreError> {
    let url = Url::parse(text.trim()).map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
    if matches!(url.scheme(), "http" | "https") {
        return Ok(url);
    }
    Err(match NOT_YET.into_iter().find(|s| *s == url.scheme()) {
        Some(scheme) => CoreError::UnsupportedLink { scheme },
        None => CoreError::InvalidUrl("it doesn't start with http:// or https://".into()),
    })
}

/// Removes the parts of a download that was to be made of several.
pub(super) async fn remove_work_folder(work: PathBuf) {
    let removal = tokio::spawn(async move {
        if let Err(e) = allmedia_assemble::discard(&work).await {
            warn!("couldn't delete {}: {e}", work.display());
        }
    });
    // It goes on by itself if it takes longer: a disk that is asleep, or a
    // download that did not stop in time and still holds the folder.
    let _ = tokio::time::timeout(REMOVAL, removal).await;
}

/// Takes back a partial file with nothing in it, which only kept a name.
pub(super) fn remove_if_empty(path: &Path) {
    if is_empty_file(path) {
        remove_file_quietly(path);
    }
}

pub(super) fn remove_file_quietly(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!("couldn't delete {}: {e}", path.display()),
    }
}
