//! What the rows show beside the jobs themselves: this is where
//! [`crate::row_facts`] meets the jobs.
//!
//! All of it is looked after on the progress tick ([`Actor::look_around`]).
//! What takes time runs in tasks or threads of its own, and the tick picks up
//! what they have found. Nothing here is waited for.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
    time::Instant,
};

use allmedia_store::{JobId, JobState};
use allmedia_thumbs::{Thumb, ThumbRequest};
use tokio::sync::oneshot;
use tracing::debug;

use super::{Actor, Entry, Phase, Run, jobs::parse_link};
use crate::{
    Conditions, CoreError, CoreEvent, DiskProblem, Failure, FailureFacts,
    caught::{as_followed, asked_first},
    choice::Found,
    failure::RunFailure,
    naming::{part_path, work_path},
    row_facts::{
        Fetched, Miss, Place, SPARE, Seen, Written, ask, is_news, is_same_host, picture_failure,
        picture_request, to_store,
    },
    task::Ended,
};

impl Actor {
    /// Runs on the progress tick.
    pub(super) async fn look_around(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let now = Instant::now();
        self.fetch_pictures(now);
        self.watch_disks(now);
        self.watch_network(now).await;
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

    // ---- network ------------------------------------------------------------

    /// A server that a job needs has said something.
    pub(super) fn has_answered(&mut self, id: JobId) {
        if let Some(entry) = self.jobs.get_mut(&id) {
            entry.row.was_sent_on = false;
        }
        self.row_facts.network.answered();
    }

    /// Whether any server has answered since the job's run began. What a page
    /// told may have been read from its link alone.
    pub(super) fn was_answered(&self, id: JobId) -> bool {
        let now = self.row_facts.net.answers();
        let entry = self.jobs.get(&id);
        entry.is_some_and(|entry| now > entry.row.answers_before)
    }

    /// What a failure says about the network, and whether the job is to wait
    /// for it. Asked before the job gets its next state. One that is
    /// `to_stop` anyway does not wait. For `was_answered` see
    /// [`Failure::is_an_answer`].
    pub(super) fn judge_failure(
        &mut self,
        id: JobId,
        failure: &Failure,
        was_answered: bool,
        to_stop: bool,
    ) {
        if failure.is_an_answer(was_answered) {
            self.has_answered(id);
        } else if let Some(server) = &failure.facts.unreached
            && let Some(entry) = self.jobs.get_mut(&id)
        {
            let network = &mut self.row_facts.network;
            let miss = Miss {
                server,
                job: (!to_stop).then_some(id),
                is_doubtful: std::mem::take(&mut entry.row.was_sent_on),
            };
            network.missed(Instant::now(), miss);
            entry.row.is_to_wait = !to_stop && network.is_down();
        }
    }

    /// The same for the end of a run, which need not be a failure.
    pub(super) fn judge_end(&mut self, id: JobId, result: &Result<Ended, RunFailure>) {
        let was_answered = self.was_answered(id);
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        match result {
            Err(RunFailure { failure, .. }) => {
                let to_stop = entry.removing.is_some() || entry.is_stopping();
                self.judge_failure(id, failure, was_answered, to_stop);
            }
            // A small file can come in between two ticks. What is made of
            // parts that are all there needs no network.
            Ok(Ended::Completed { bytes, .. }) => {
                let has_parts = matches!(
                    &entry.run,
                    Some(Run { phase: Phase::Downloading(control), .. }) if control.has_parts()
                );
                if !has_parts && entry.row.has_grown(*bytes) {
                    self.has_answered(id);
                }
            }
            Ok(_) => {}
        }
    }

    /// While there is no network, asks for it now and then. Tells when it is
    /// back, and sends on what has waited for it.
    async fn watch_network(&mut self, now: Instant) {
        let mut found = None;
        while let Some(answer) = self.row_facts.look.try_join_next() {
            // A look that crashed has found nobody.
            let (server, seen) = answer.unwrap_or((String::new(), Seen::Nobody));
            found = (seen == Seen::Answers).then_some(server);
            self.row_facts.network.looked(now, seen != Seen::Nobody);
        }
        if self.row_facts.network.is_down() {
            let is_of_use =
                |entry: &Entry| entry.run.is_some() || self.wanted_server(entry).is_some();
            if !self.jobs.values().any(is_of_use) {
                // Nobody needs it, and nobody could be asked for it.
                self.row_facts.network.answered();
            } else if self.row_facts.network.is_due(now) {
                self.look_for_network(now);
            }
        }

        if self.row_facts.conditions.no_network && !self.row_facts.network.is_down() {
            self.tell_conditions(|conditions| conditions.no_network = false);
            self.network_is_back(found).await;
        }
    }

    /// Asks one of the servers that jobs wait for. The list of them is made
    /// only for this: it can come from thousands of jobs.
    fn look_for_network(&mut self, now: Instant) {
        let jobs = self.order.iter().filter_map(|id| self.jobs.get(id));
        let mut known = HashSet::new();
        let servers = jobs
            .filter_map(|entry| self.wanted_server(entry))
            .filter(|server| known.insert(server.clone()));
        let servers: Vec<String> = servers.collect();
        if let Some(server) = self.row_facts.network.whom_to_ask(now, &servers) {
            debug!(server, "looking for the network");
            let net = self.row_facts.net.clone();
            self.row_facts.look.spawn(async move {
                let seen = ask(net, &server).await;
                (server, seen)
            });
        }
    }

    /// Where a job would go now if there were a network. `None` for one that
    /// has no need of it: its server is nobody to ask. Such is one that is
    /// paused, and one that waits in the queue for its time, or in one that is
    /// stopped, unless its link is still to be read.
    fn wanted_server(&self, entry: &Entry) -> Option<String> {
        let is_wanted =
            self.is_ready(entry) || self.may_be_read(entry) || entry.waits_for_network();
        if !is_wanted || entry.removing.is_some() {
            return None;
        }
        self.server_of(entry)
    }

    /// The server a job needs first: the one it could not reach, or else that
    /// of the link it goes for.
    fn server_of(&self, entry: &Entry) -> Option<String> {
        let unreached = entry.meta.facts.unreached.as_ref();
        if let Some(unreached) = unreached.filter(|unreached| !unreached.is_proxy) {
            return Some(unreached.server.clone());
        }
        let link = parse_link(&entry.rec.url).ok()?;
        let link = asked_first(&entry.meta, link, self.media.sites())?;
        let is_web = matches!(link.scheme(), "http" | "https");
        is_web.then(|| link.origin().ascii_serialization())
    }

    /// The user wants this job to run, so if there is no network, its server
    /// is asked now and not after the pause.
    pub(super) fn look_for_network_of(&mut self, id: JobId) {
        if self.row_facts.network.is_down()
            && let Some(entry) = self.jobs.get(&id)
            && let Some(server) = self.wanted_server(entry)
        {
            self.row_facts.network.hurry(Instant::now(), server);
        }
    }

    /// If a failure showed that there is no network, tells so, and marks the
    /// jobs that had failed before that was clear. All in one step with the
    /// failure: on the next tick the network can be back, and
    /// then it is what was told here that sends the jobs on.
    pub(super) async fn note_no_network(&mut self) {
        if self.row_facts.network.is_down() {
            self.tell_conditions(|conditions| conditions.no_network = true);
        }
        for id in self.row_facts.network.take_waiting() {
            let Ok(entry) = self.visible_mut(id) else {
                continue;
            };
            let has_failed = matches!(entry.rec.state, JobState::Failed { .. });
            if has_failed && entry.meta.facts.unreached.is_some() && !entry.meta.waits_for_network {
                entry.meta.waits_for_network = true;
                self.save_meta(id).await;
                self.announce(id);
            }
        }
    }

    /// A job that waits for the network does so no more. The failure is
    /// history: it was not the job's.
    pub(super) async fn end_wait(&mut self, id: JobId, next: JobState) {
        if let Some(entry) = self.jobs.get_mut(&id) {
            entry.meta.waits_for_network = false;
            entry.meta.failure = None;
            entry.meta.facts = FailureFacts::default();
            self.save_meta(id).await;
            self.set_state(id, next).await;
        }
    }

    /// Sends on all that has waited: to the queue, where the user's schedule
    /// counts as for any other. `found` is the server that has answered,
    /// if it was asked for this. Not one that only takes connections: its job
    /// can fail as if nobody were there, and if that said anything about the
    /// network, the job would wait for it again and again.
    async fn network_is_back(&mut self, found: Option<String>) {
        for id in self.visible_where(Entry::waits_for_network) {
            let server = self.jobs.get(&id).and_then(|entry| self.server_of(entry));
            let has_answered = (server.zip(found.as_ref()))
                .is_some_and(|(server, found)| is_same_host(&server, found));
            self.end_wait(id, JobState::Queued).await;
            // When its time comes, or its queue is started, it is long ago
            // that the network came back, and says nothing about its server.
            let goes =
                (self.jobs.get(&id)).is_some_and(|e| self.is_ready(e) || self.may_be_read(e));
            if let Some(entry) = self.jobs.get_mut(&id) {
                entry.row.was_sent_on = !has_answered && goes;
            }
        }
        self.row_facts.pictures.try_again();
        self.schedule().await;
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
        // Without a network it would only be tried for nothing.
        let may_ask = !self.row_facts.network.is_down();
        let request_of = |id| wanted_picture(jobs.get(&id)?);
        let come = (self.row_facts.pictures).step(now, may_ask, request_of);
        for fetched in come {
            let Fetched { id, link, .. } = fetched;
            let Ok(Some(picture)) = fetched.picture else {
                continue;
            };
            if !fetched.was_here {
                self.row_facts.network.answered();
            }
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
                let was_here = thumbs.cached(&request.url).is_some();
                let picture = thumbs.get(request).await;
                let what = picture.map_err(|e| picture_failure(&e))?;
                // Without a picture it is not known whether anybody was asked.
                let was_asked = !was_here && what.is_some();
                Ok(Found { what, was_asked })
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
/// download knows best; without its word it is what is still to be written, or
/// at least what is missing of the file.
fn room_it_needs(entry: &Entry) -> Option<u64> {
    if let Some(DiskProblem::Full { room: Some(room) }) = entry.meta.facts.disk {
        return Some(room.needed);
    }
    let missing = || Some(entry.rec.total?.saturating_sub(entry.rec.downloaded));
    Some(entry.to_write.or_else(missing)?.saturating_add(SPARE))
}

/// What to fetch for a job that has a picture and doesn't have it here.
fn wanted_picture(entry: &Entry) -> Option<ThumbRequest> {
    if entry.removing.is_some() || entry.row.picture.is_some() {
        return None;
    }
    let link = parse_link(entry.meta.thumbnail.as_deref()?).ok()?;
    // The page that has told it, with the headers that are for that.
    let rec = as_followed(&entry.rec, &entry.meta);
    let page = parse_link(&rec.url).ok()?;
    Some(picture_request(link, &page, &rec.headers))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_extract::{
        BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Registry, Url,
    };
    use tokio::sync::broadcast::{self, Receiver};

    use super::*;
    use crate::{AddRequest, CaughtPage, CoreConfig, FailureKind, Unreached, meta::JobMeta};

    /// An actor nobody runs, with a job for each of `N` servers. All of them
    /// run, and none does anything.
    async fn running<const N: usize>() -> (Actor, [JobId; N], Receiver<CoreEvent>) {
        let mut config = CoreConfig::new(std::env::temp_dir().join("amd-never-written"));
        config.extractors = Registry::new();
        let (events, heard) = broadcast::channel(1024);
        let mut actor = Actor::load(config, events).await.unwrap();
        // The test says what runs.
        actor.max_active = 0;
        let mut ids = Vec::new();
        for n in 0..N {
            // On this machine every port is a server of its own.
            let link = format!("http://127.0.0.1:{}/file.bin", n + 1);
            let id = actor.add(AddRequest::new(link)).await.unwrap();
            actor.is_read(id).await;
            let task = tokio::spawn(std::future::pending::<()>());
            actor.jobs.get_mut(&id).unwrap().run = Some(Run {
                generation: u64::MAX,
                task: task.abort_handle(),
                phase: Phase::Probing,
                pause_requested: false,
                is_reading: false,
            });
            actor.set_state(id, JobState::Probing).await;
            ids.push(id);
        }
        (actor, ids.try_into().unwrap(), heard)
    }

    /// The run of a job ends because its server says nothing.
    async fn ends_unreached(actor: &mut Actor, id: JobId) {
        let server = actor.server_of(&actor.jobs[&id]).unwrap();
        let facts = FailureFacts {
            unreached: Some(Box::new(Unreached {
                server,
                ..Unreached::default()
            })),
            ..FailureFacts::default()
        };
        let failure = Failure::new(FailureKind::Network, "nobody there").with(facts);
        actor.finished(id, Err(failure.into())).await;
    }

    fn meta(actor: &Actor, id: JobId) -> &JobMeta {
        &actor.jobs[&id].meta
    }

    fn told_of_the_end(heard: &mut Receiver<CoreEvent>) -> usize {
        std::iter::from_fn(|| heard.try_recv().ok())
            .filter(|event| matches!(event, CoreEvent::AllFinished(_)))
            .count()
    }

    #[tokio::test]
    async fn nothing_has_finished_when_the_last_to_end_shows_that_others_wait() {
        let (mut actor, [first, last], mut heard) = running().await;
        ends_unreached(&mut actor, first).await;
        assert!(!meta(&actor, first).waits_for_network, "it may be alone");
        // The user has had enough of this one, so it does not wait.
        let run = actor.jobs.get_mut(&last).unwrap().run.as_mut();
        run.unwrap().pause_requested = true;
        ends_unreached(&mut actor, last).await;
        assert!(meta(&actor, first).waits_for_network);
        assert!(!meta(&actor, last).waits_for_network);
        assert_eq!(told_of_the_end(&mut heard), 0);
        // Pausing the one that waits finishes nothing either.
        actor.pause(first).await.unwrap();
        actor.schedule().await;
        actor.look_around().await;
        assert!(!actor.row_facts.network.is_down());
        assert_eq!(told_of_the_end(&mut heard), 0);
    }

    #[tokio::test]
    async fn a_try_after_a_full_disk_needs_room_for_what_the_parts_become() {
        let (mut actor, [id], _heard) = running().await;
        let entry = actor.jobs.get_mut(&id).unwrap();
        entry.meta.facts.disk = Some(DiskProblem::Full { room: None });
        assert_eq!(room_it_needs(entry), None);
        (entry.rec.total, entry.rec.downloaded) = (Some(100), 40);
        assert_eq!(room_it_needs(entry), Some(60 + SPARE));
        let half = r#"{"file":{"total":90,"etag":null,"last_modified":null,
            "segments":[{"start":0,"end":89,"downloaded":30}]}}"#;
        entry.rec.resume = Some(format!(
            r#"{{"assembly":{{"version":1,"parts":[{{"shape":"file","saved":{half}}},
                {{"shape":"file","saved":{{"complete":{{"bytes":10}}}}}}]}}}}"#
        ));
        entry.read_saved();
        assert_eq!(room_it_needs(entry), Some(60 + 100 + SPARE));
    }

    /// Knows the pages of one host, and nobody asks it for more.
    struct Site;

    impl Extractor for Site {
        fn id(&self) -> &'static str {
            "testsite"
        }

        fn matches(&self, url: &Url) -> bool {
            url.host_str() == Some("site.example")
        }

        fn extract<'a>(
            &'a self,
            _: &'a ExtractCx,
            _: &'a Url,
        ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
            Box::pin(async { Err(ExtractError::NotFound) })
        }
    }

    #[tokio::test]
    async fn a_caught_link_needs_the_server_of_the_link_it_goes_for() {
        let mut config = CoreConfig::new(std::env::temp_dir().join("amd-never-written"));
        config.extractors = Registry::new();
        config.extractors.add(Site);
        let (events, _heard) = broadcast::channel(16);
        let mut actor = Actor::load(config, events).await.unwrap();
        // Nothing runs, and so nobody is asked for anything.
        actor.max_active = 0;
        let (site, cdn) = ("https://site.example", "https://cdn.example");
        let stream = "https://r1.googlevideo.com/videoplayback";
        for (link, page, wants_link, server) in [
            // Its page is read first, or it is not.
            (
                "https://cdn.example/7",
                "https://site.example/7",
                false,
                Some(site),
            ),
            (
                "https://cdn.example/7",
                "https://site.example/7",
                true,
                Some(cdn),
            ),
            (
                "https://cdn.example/7",
                "https://blog.example/7",
                false,
                Some(cdn),
            ),
            // It ends without a word from anybody.
            (stream, "https://www.youtube.com/", false, None),
        ] {
            let page = CaughtPage {
                url: page.into(),
                title: None,
                wants_link,
            };
            let request = AddRequest {
                page: Some(page),
                ..AddRequest::new(link)
            };
            let id = actor.add(request).await.unwrap();
            actor.is_read(id).await;
            let wanted = actor.wanted_server(&actor.jobs[&id]);
            assert_eq!(wanted.as_deref(), server, "{link}");
        }

        // It has gone for the page. That one told of the picture, too.
        let request = AddRequest {
            headers: vec![("Cookie".into(), "k=1".into())],
            ..AddRequest::new("http://127.0.0.1:9/7")
        };
        let id = actor.add(request).await.unwrap();
        actor.is_read(id).await;
        let entry = actor.jobs.get_mut(&id).unwrap();
        entry.meta.thumbnail = Some("http://127.0.0.1:9/7.jpg".into());
        let picture = wanted_picture(entry).unwrap();
        assert!(picture.page_is_local && !picture.headers.is_empty());
        entry.meta.caught = Some(crate::caught::example());
        let picture = wanted_picture(entry).unwrap();
        assert!(!picture.page_is_local && picture.headers.is_empty());
        assert_eq!(actor.wanted_server(&actor.jobs[&id]).as_deref(), Some(site));
    }

    #[tokio::test]
    async fn a_network_that_is_back_before_the_next_tick_sends_all_on() {
        let (mut actor, [a, b], mut heard) = running().await;
        let queued = AddRequest::new("http://127.0.0.1:9/file.bin");
        let queued = actor.add(queued).await.unwrap();
        actor.is_read(queued).await;
        ends_unreached(&mut actor, a).await;
        ends_unreached(&mut actor, b).await;
        assert!(actor.jobs[&a].waits_for_network() && actor.jobs[&b].waits_for_network());
        // Nor is a new link looked at before that.
        let new = AddRequest::new("http://127.0.0.1:9/new.bin");
        let new = actor.add(new).await.unwrap();
        assert_eq!(actor.jobs[&new].rec.state, JobState::Queued);
        // Bytes of another download, in the same moment.
        actor.row_facts.network.answered();
        actor.max_active = 1;
        actor.look_around().await;
        let states = [a, b, queued].map(|id| actor.jobs[&id].rec.state.clone());
        let want = [JobState::Probing, JobState::Queued, JobState::Queued];
        assert_eq!(states, want);
        assert!(actor.jobs[&new].is_reading());
        let told = std::iter::from_fn(|| heard.try_recv().ok());
        let told = told.filter_map(|event| match event {
            CoreEvent::Conditions(now) => Some(now.no_network),
            _ => None,
        });
        assert_eq!(told.collect::<Vec<_>>(), [true, false]);
    }
}
