//! A job whose link leads to several items makes way for one job for each.
//!
//! The database has no single step for that, so the order of the writes does
//! the work of one. First come the rows of the new jobs; each says whose
//! place it takes and how many there are (`Member`). Then the row of the old
//! job goes, and only now do the new jobs exist for anybody: until then none
//! is in memory, starts, or can be changed or removed. So wherever the app is
//! cut off, the rows tell what to do at the next start (`Actor::tidy`):
//!
//! - The old job is there and some of the new ones are missing: these rows
//!   go, and the old job finds its list again.
//! - The old job is there and so are all of the new ones: the old job goes.
//! - The old job is gone: it was all done.
//!
//! Where a row can't be deleted then, the old job is kept in either case: it
//! has everything the new ones were made of.
//!
//! That holds only while the rows of one attempt are all there is, so an
//! attempt that fails takes its rows back, and the next one does not begin
//! before they are gone.
//!
//! A list can have thousands of items, and an event for each at once would
//! push others out of the channel before a UI has read them. The new jobs
//! are told a few at a time, on the progress ticks. A job that has not been
//! told yet sends no other event: its `Added` shows it as it is by then.

use std::collections::{HashMap, HashSet};

use allmedia_extract::types::Playlist;
use allmedia_store::{JobId, JobRecord, Store, StoreError};
use tracing::info;

use super::{
    Actor, EVENTS_PER_TICK, Entry,
    save::{Part, Unsaved},
    timetable::{expected_name, sort},
    view,
};
use crate::{
    CoreError, CoreEvent, DiskProblem, Failure,
    caught::as_followed,
    list::{checked, children, choose_again, cut_off, may_expand, order_key},
    meta::JobMeta,
};

/// An event about one of many jobs that is still to be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum News {
    Added(JobId),
    /// Something about it that a new rule of the user's has changed.
    Changed(JobId),
    Removed(JobId),
}

impl Actor {
    /// Makes the rows of a database into the list as it was: without what
    /// replacements left that were cut off, and with the items of a list in
    /// the place of the job they replaced.
    pub(super) async fn tidy(
        store: &Store,
        unsaved: &mut Unsaved,
        rows: &mut Vec<(JobRecord, JobMeta)>,
    ) {
        let mut gone = HashSet::new();
        for cut in cut_off(rows) {
            info!(id = %cut.parent, "the app was cut off while this list became its items");
            if cut.is_whole && store.delete_job(cut.parent).await.is_ok() {
                gone.insert(cut.parent);
                continue;
            }
            for id in cut.children {
                let result = store.delete_job(id).await;
                unsaved.note(id, Part::Removal, &result);
                gone.insert(id);
            }
        }
        rows.retain(|(rec, _)| !gone.contains(&rec.id));
        rows.sort_by_cached_key(|(rec, meta)| order_key(rec, meta));
    }

    /// The run of a job has ended with a list. The job is replaced, or fails
    /// where that is not possible.
    ///
    /// The new jobs are queued, as this one was: a job that was paused
    /// meanwhile has no run any more and is still whole.
    pub(super) async fn listed(&mut self, id: JobId, list: Playlist) {
        let Some(entry) = self.jobs.get(&id) else {
            return;
        };
        let chosen = entry.meta.items.clone();
        if chosen.is_some() && entry.meta.list_len != Some(list.entries.len()) {
            // The places the user chose may be other items by now.
            self.ask_again(id);
            let failure = choose_again("the list has changed since you chose from it");
            return self.finished(id, Err(failure.into())).await;
        }
        match self.expand(id, &list, chosen.as_deref()).await {
            Ok(()) => {
                self.schedule().await;
                self.check_shutdown().await;
            }
            Err(failure) => self.finished(id, Err(failure.into())).await,
        }
    }

    /// Puts jobs for the items the user took from `list`, which is what the
    /// waiting job offered, in the place of that job.
    pub(super) async fn choose_items(
        &mut self,
        id: JobId,
        list: &Playlist,
        items: Vec<usize>,
        selector: Option<String>,
    ) -> Result<(), CoreError> {
        let items = checked(items, list.entries.len())?;
        let entry = self.visible_mut(id)?;
        let before = entry.meta.selector.clone();
        if selector.is_some() {
            entry.meta.selector = selector;
        }
        let done = self.expand(id, list, Some(&items)).await;
        if done.is_err()
            && let Some(entry) = self.jobs.get_mut(&id)
        {
            entry.meta.selector = before;
        }
        done.map_err(CoreError::Failed)
    }

    /// Replaces a job by one for each entry of `list`, or for the `chosen`
    /// ones. When this fails, the job is as it was.
    async fn expand(
        &mut self,
        id: JobId,
        list: &Playlist,
        chosen: Option<&[usize]>,
    ) -> Result<(), Failure> {
        let Some(Entry { rec, meta, .. }) = self.jobs.get(&id) else {
            return Ok(());
        };
        let rec = &*as_followed(rec, meta);
        let member = meta.member.as_ref();
        let others = member.map_or(0, |m| self.jobs_of(m.root).saturating_sub(1));
        let adding = chosen.map_or(list.entries.len(), <[_]>::len);
        may_expand(&rec.url, member, adding, others)?;
        let new = children(rec, meta, list, chosen);
        self.store_instead(id, &new).await.map_err(|e| {
            let words = format!("couldn't save the items of this list: {e}");
            Failure::disk(DiskProblem::Other, words)
        })?;
        info!(%id, items = new.len(), "a list became one download for each item");
        self.take_place(id, new);
        Ok(())
    }

    /// How many jobs the link of the job `root` has become by now.
    fn jobs_of(&self, root: JobId) -> usize {
        let is_of = |e: &&Entry| e.meta.member.as_ref().is_some_and(|m| m.root == root);
        self.jobs.values().filter(is_of).count()
    }

    /// Writes `new` in place of `id`, in the order described above.
    async fn store_instead(
        &mut self,
        id: JobId,
        new: &[(JobRecord, JobMeta)],
    ) -> Result<(), StoreError> {
        self.save_removals().await?;
        let mut result = Ok(());
        let mut written = 0;
        for (rec, _) in new {
            result = self.store.insert_job(rec.clone()).await;
            if result.is_err() {
                break;
            }
            written += 1;
        }
        if result.is_ok() {
            result = self.store.delete_job(id).await;
        }
        if result.is_err() {
            for (rec, _) in &new[..written] {
                self.save(rec.id, Part::Removal).await;
            }
        }
        result
    }

    /// The same in memory, with the events for it.
    fn take_place(&mut self, id: JobId, new: Vec<(JobRecord, JobMeta)>) {
        self.unsaved.forget(id);
        self.jobs.remove(&id);
        let ids: Vec<JobId> = new.iter().map(|(rec, _)| rec.id).collect();
        self.news.extend(ids.iter().copied().map(News::Added));
        // Also for one whose own `Added` was never sent, as for an item that
        // is a list itself: a UI may have listed it meanwhile.
        self.news.push_back(News::Removed(id));
        if let Some(at) = self.order.iter().position(|j| *j == id) {
            self.order.splice(at..=at, ids);
        }
        for (rec, meta) in new {
            let mut entry = Entry::new(rec, meta);
            let name = expected_name(&entry.rec, &entry.meta);
            sort(&self.timetable, &entry.meta, &mut entry.rec, &name);
            entry.is_told = false;
            let id = entry.rec.id;
            self.jobs.insert(id, entry);
            self.find_picture(id, false);
        }
    }

    /// Tells the UIs of the next few jobs that came with many. Runs on
    /// the progress tick.
    pub(super) fn announce_news(&mut self) {
        if self.news.is_empty() {
            return;
        }
        let next: Vec<News> = self
            .news
            .drain(..EVENTS_PER_TICK.min(self.news.len()))
            .collect();
        // All places in one walk: one for each job would add up.
        let waiting = self.order.iter().filter(|id| {
            let entry = self.jobs.get(id);
            entry.is_some_and(Entry::is_waiting)
        });
        let places: HashMap<JobId, usize> = waiting.copied().zip(1..).collect();
        for news in next {
            let event = match news {
                News::Removed(id) => CoreEvent::Removed(id),
                News::Added(id) | News::Changed(id) => {
                    // It may be gone again.
                    let Some(entry) = self.jobs.get_mut(&id).filter(|e| e.removing.is_none())
                    else {
                        continue;
                    };
                    let is_new = matches!(news, News::Added(_));
                    // Its `Added` will tell the change too.
                    if !is_new && !entry.is_told {
                        continue;
                    }
                    entry.is_told = true;
                    entry.told_position = places.get(&id).copied();
                    entry.told_scheduled = entry.scheduled(&self.timetable);
                    let view = view(entry, entry.told_position, &self.timetable);
                    match is_new {
                        true => CoreEvent::Added(view),
                        false => CoreEvent::Changed(view),
                    }
                }
            };
            self.emit(event);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_extract::{Registry, Url, types::PlaylistEntry};
    use allmedia_store::JobState;
    use tokio::sync::broadcast;

    use super::*;
    use crate::{AddRequest, CoreConfig};

    /// An actor nobody runs, with a paused job that found a list of `n`
    /// items. No link is ever fetched.
    async fn expanded(n: usize) -> (Actor, broadcast::Receiver<CoreEvent>, JobId) {
        let mut config = CoreConfig::new(std::env::temp_dir().join("amd-never-written"));
        config.extractors = Registry::new();
        config.max_active = Some(1);
        let (events, receiver) = broadcast::channel(4096);
        let mut actor = Actor::load(config, events).await.unwrap();
        let request = AddRequest {
            paused: true,
            ..AddRequest::new("http://127.0.0.1:9/list")
        };
        let id = actor.add(request).await.unwrap();
        actor.expand(id, &list_of(n), None).await.unwrap();
        (actor, receiver, id)
    }

    fn list_of(n: usize) -> Playlist {
        let link = |n| Url::parse(&format!("http://127.0.0.1:9/{n}.bin")).unwrap();
        Playlist {
            extractor: "test".into(),
            id: "1".into(),
            title: None,
            webpage_url: link(0),
            entries: (0..n)
                .map(|n| PlaylistEntry::Url { url: link(n) })
                .collect(),
            left_out: vec![],
        }
    }

    #[tokio::test]
    async fn new_jobs_are_told_a_few_at_a_time_and_as_they_are_by_then() {
        let (mut actor, mut events, list) = expanded(450).await;
        let ids = actor.order.clone();
        assert_eq!(ids.len(), 450);
        let mut told = move || {
            let mut told = Vec::new();
            while let Ok(event) = events.try_recv() {
                told.push(event);
            }
            told
        };
        assert!(matches!(told().as_slice(), [CoreEvent::Added(j)] if j.id == list));

        // One is paused and one removed before anybody has heard of them. A
        // UI that has listed them meanwhile must hear of the removal.
        actor.pause(ids[1]).await.unwrap();
        actor.remove(ids[2], false).await.unwrap();
        assert_eq!(told(), [CoreEvent::Removed(ids[2])]);
        actor.queue_moved = true;
        actor.announce_queue();
        assert_eq!(told(), [], "no news of a place before that of the job");

        let mut added = Vec::new();
        for sent in [199, 200, 50] {
            actor.announce_news();
            let mut news = told();
            if sent == 50 {
                assert_eq!(news.pop(), Some(CoreEvent::Removed(list)));
            }
            assert_eq!(news.len(), sent);
            added.extend(news.into_iter().map(|event| match event {
                CoreEvent::Added(j) => j,
                other => panic!("{other:?}"),
            }));
        }
        assert_eq!(added, actor.views());
        assert_eq!(added[1].state, JobState::Paused);
        assert_eq!(added[2].details.queue_position, Some(2));
        actor.announce_news();
        actor.announce_queue();
        assert_eq!(told(), [], "nothing is told twice");
    }
    #[tokio::test]
    async fn a_job_replaced_before_it_was_told_goes_from_a_ui_that_listed_it() {
        let (mut actor, mut events, _) = expanded(3).await;
        // A UI that begins now sees the new jobs before their events.
        while events.try_recv().is_ok() {}
        let mut known: HashSet<JobId> = actor.views().iter().map(|j| j.id).collect();
        let inner = actor.order[0];
        assert!(known.contains(&inner));
        actor.expand(inner, &list_of(2), None).await.unwrap();

        actor.announce_news();
        while let Ok(event) = events.try_recv() {
            match event {
                CoreEvent::Added(j) => {
                    known.insert(j.id);
                }
                CoreEvent::Removed(id) => {
                    known.remove(&id);
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(known, actor.order.iter().copied().collect());
        assert_eq!(known.len(), 4);

        // What a job says of its place is enough to put them in order.
        let mut views = actor.views();
        views.sort_by_key(|j| j.id);
        assert_ne!(views, actor.views());
        views.sort_by_key(|j| {
            let place = j.details.playlist.clone().unwrap();
            (j.created_at, place.root, place.path)
        });
        assert_eq!(views, actor.views());
    }
}
