//! What the rows show beside the jobs themselves: this is where
//! [`crate::row_facts`] meets the jobs.
//!
//! All of it is looked after on the progress tick ([`Actor::look_around`]).
//! What takes time runs in tasks or threads of its own, and the tick picks up
//! what they have found. Nothing here is waited for.

use std::{collections::HashMap, path::Path, sync::Arc, time::Instant};

use allmedia_store::JobId;
use allmedia_thumbs::{Thumb, ThumbRequest};
use tokio::sync::oneshot;

use super::{Actor, Entry, Phase, jobs::parse_link};
use crate::{
    Conditions, CoreError, CoreEvent, DiskProblem,
    naming::{part_path, work_path},
    row_facts::{
        Fetched, Place, SPARE, Written, is_news, picture_failure, picture_request, to_store,
    },
};

impl Actor {
    /// Runs on the progress tick.
    pub(super) fn look_around(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let now = Instant::now();
        self.fetch_pictures(now);
        self.watch_disks(now);
    }

    fn tell_conditions(&mut self, change: impl FnOnce(&mut Conditions)) {
        let mut conditions = Conditions::clone(&self.row_facts.conditions);
        change(&mut conditions);
        if conditions != *self.row_facts.conditions {
            self.row_facts.conditions = Arc::new(conditions);
            let conditions = self.row_facts.conditions.clone();
            self.emit(CoreEvent::Conditions(conditions));
        }
    }

    // ---- disks --------------------------------------------------------------

    /// Looks at the disks when it is time, and at what was found there. It
    /// sleeps while nobody listens and nothing runs.
    fn watch_disks(&mut self, now: Instant) {
        if self.row_facts.disks.take(now) {
            self.judge_disks();
        }
        if !self.row_facts.disks.is_due(now) {
            return;
        }
        let is_of_use =
            self.events.receiver_count() > 0 || self.jobs.values().any(|entry| entry.run.is_some());
        if is_of_use {
            let places = self.writing_to().into_iter().map(|(folder, jobs)| Place {
                folder: folder.to_owned(),
                files: jobs.into_iter().filter_map(written_by).collect(),
            });
            let places = places.collect();
            self.row_facts.disks.look(now, places);
        }
    }

    /// The folders that count, each with the jobs that write there now: first
    /// the one for new downloads, then those of jobs that run, that wait for a
    /// choice, or that found their disk full.
    fn writing_to(&self) -> Vec<(&Path, Vec<&Entry>)> {
        let mut folders = vec![(self.preferences.folder(), Vec::new())];
        let mut known = HashMap::from([(self.preferences.folder(), 0)]);
        let jobs = self.order.iter().filter_map(|id| self.jobs.get(id));
        for entry in jobs.filter(|e| e.removing.is_none()) {
            let runs = entry.run.is_some();
            if !runs && !entry.awaits_choice() && !entry.lacked_room() {
                continue;
            }
            let at = *known.entry(entry.folder()).or_insert_with(|| {
                folders.push((entry.folder(), Vec::new()));
                folders.len() - 1
            });
            if runs {
                folders[at].1.push(entry);
            }
        }
        folders
    }

    /// Tells what the looks at the disks mean, if that is new.
    fn judge_disks(&mut self) {
        let disks = &self.row_facts.disks;
        if !disks.looked_at(self.preferences.folder()) {
            // The folder has changed since. Its disk is looked at in a moment.
            return;
        }
        let needs = self.writing_to().into_iter().map(|(folder, jobs)| {
            let taken = disks.seen(folder).map(|seen| &seen.taken);
            let taken_by = |entry| {
                let written = written_by(entry)?;
                taken?.get(&written.path).copied()
            };
            let bytes = jobs
                .into_iter()
                .map(|entry| still_to_store(entry, taken_by(entry).unwrap_or_default()));
            (folder.to_owned(), bytes.fold(0, u64::saturating_add))
        });
        let needs: Vec<_> = needs.collect();
        let disks = disks.space(&needs);
        if is_news(&self.row_facts.conditions.disks, &disks) {
            self.tell_conditions(|conditions| conditions.disks = disks);
        }

        let mut changed = Vec::new();
        for (id, entry) in &mut self.jobs {
            if entry.removing.is_some() || !entry.lacked_room() {
                continue;
            }
            let Some(seen) = self.row_facts.disks.seen(entry.folder()) else {
                continue;
            };
            let has_room = room_it_needs(entry).is_some_and(|needed| needed <= seen.disk.free);
            if entry.row.has_room != has_room {
                entry.row.has_room = has_room;
                changed.push(*id);
            }
        }
        for id in changed {
            self.announce(id);
        }
    }

    // ---- pictures -----------------------------------------------------------

    /// Gives a job its picture, if that is here and it has none. If it is
    /// not, it is fetched: `soon`, or when there is time. Returns whether
    /// there is something to tell.
    pub(super) fn find_picture(&mut self, id: JobId, soon: bool) -> bool {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return false;
        };
        let (None, Some(link)) = (&entry.row.picture, &entry.meta.thumbnail) else {
            return false;
        };
        entry.row.picture = self.row_facts.pictures.cached(link);
        let is_here = entry.row.picture.is_some();
        if !is_here {
            self.row_facts.pictures.want(id, soon);
        }
        is_here
    }

    fn fetch_pictures(&mut self, now: Instant) {
        if self.row_facts.pictures.is_idle() {
            return;
        }
        let jobs = &self.jobs;
        let come = (self.row_facts.pictures).step(now, true, |id| wanted_picture(jobs.get(&id)?));
        for Fetched { id, link, picture } in come {
            let Ok(Some(picture)) = picture else {
                continue;
            };
            let entry = self.jobs.get_mut(&id).filter(|e| e.removing.is_none());
            // Its page may have told another link in the meantime.
            if let Some(entry) = entry
                && entry.meta.thumbnail.as_deref() == Some(link.as_str())
            {
                entry.row.picture = Some(picture);
                self.announce(id);
            }
        }
    }

    /// Answers with the picture behind a link, for [`crate::CoreHandle::picture`].
    pub(super) fn picture(
        &self,
        link: &str,
        page: &str,
        reply: oneshot::Sender<Result<Option<Thumb>, CoreError>>,
    ) {
        let request = parse_link(page).and_then(|page| {
            let is_its_job = |e: &&Entry| e.removing.is_none() && e.rec.url == page.as_str();
            let job = self.jobs.values().find(is_its_job);
            let headers = job.map_or(&[][..], |e| &e.rec.headers);
            Ok(picture_request(parse_link(link)?, &page, headers))
        });
        match (request, self.row_facts.pictures.thumbs()) {
            (Ok(request), Some(thumbs)) => self.look(None, reply, async move {
                let picture = thumbs.get(request).await;
                picture.map_err(|e| picture_failure(&e))
            }),
            (Ok(_), None) => {
                let _ = reply.send(Ok(None));
            }
            (Err(e), _) => {
                let _ = reply.send(Err(e));
            }
        }
    }
}

/// What a job that runs writes to.
fn written_by(entry: &Entry) -> Option<Written> {
    let dest = entry.rec.dest.as_deref()?;
    let (path, with_pieces) = match &entry.run.as_ref()?.phase {
        Phase::Downloading(control) if control.has_parts() => {
            (work_path(dest, entry.rec.id), control.is_finishing())
        }
        _ => (part_path(dest), false),
    };
    Some(Written { path, with_pieces })
}

/// The bytes a job that runs still has to find room for, when it takes up
/// `taken` by now. 0 if its size is not known.
fn still_to_store(entry: &Entry, taken: u64) -> u64 {
    let (mut total, mut downloaded) = (entry.rec.total, entry.rec.downloaded);
    let mut from_parts = false;
    if let Some(Phase::Downloading(control)) = entry.run.as_ref().map(|run| &run.phase) {
        let progress = control.progress();
        total = progress.total.or(total);
        downloaded = progress.downloaded;
        from_parts = control.has_parts();
    }
    to_store(total.unwrap_or_default(), downloaded, taken, from_parts)
}

/// How much must be free for another try of a job whose disk was full. The
/// download knows best; without its word it is what is missing of the file.
fn room_it_needs(entry: &Entry) -> Option<u64> {
    if let Some(DiskProblem::Full { room: Some(room) }) = entry.meta.facts.disk {
        return Some(room.needed);
    }
    let missing = entry.rec.total?.saturating_sub(entry.rec.downloaded);
    Some(missing.saturating_add(SPARE))
}

/// What to fetch for a job that has a picture and doesn't have it here.
fn wanted_picture(entry: &Entry) -> Option<ThumbRequest> {
    if entry.removing.is_some() || entry.row.picture.is_some() {
        return None;
    }
    let link = parse_link(entry.meta.thumbnail.as_deref()?).ok()?;
    let page = parse_link(&entry.rec.url).ok()?;
    Some(picture_request(link, &page, &entry.rec.headers))
}
