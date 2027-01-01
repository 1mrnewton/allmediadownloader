//! The actor's side of [`crate::fresh`]: the jobs that wait for a link, the
//! looks at those that are added meanwhile, and what becomes of the job that
//! gets one.

use allmedia_engine::SourceRequest;
use allmedia_net::Url;
use allmedia_store::JobId;
use tokio::{sync::oneshot, task::JoinSet, time::Instant};
use tracing::info;

use super::{Actor, Entry, parse_link, save::Part};
use crate::{
    AddRequest, Batch, CoreError, caught,
    fresh::{
        Added, Adds, ByHand, Found, Judged, LONGEST_LOOK, Look, Near, NewLink, Verdict, Wanted,
        offer, page_to_open,
    },
    media::{Plan, link_request},
    source::raised,
    task::Internal,
    torrents::asked::Adding,
};

const NOTHING_TO_DO: CoreError =
    CoreError::NotAllowed("this download doesn't need a fresh link, or finds one by itself");

impl Actor {
    /// Marks a job as waiting for its link, and answers with the page to open.
    pub(super) fn wait_for_fresh_link(&mut self, id: JobId) -> Result<String, CoreError> {
        let now = self.config.clock.now();
        let number = self.links_asked + 1;
        let entry = self.visible_mut(id)?;
        if offer(&entry.rec, &entry.meta, &entry.fresh).is_none() {
            return Err(NOTHING_TO_DO);
        }
        let Some(page) = page_to_open(&entry.rec, &entry.meta) else {
            return Err(CoreError::NotAllowed(
                "nobody knows on which page to get another link for this download",
            ));
        };
        entry.fresh.wait(now, number);
        self.links_asked = number;
        info!(%id, "waiting for a fresh link from the browser");
        self.announce(id);
        Ok(page.into())
    }

    /// Takes the mark of the jobs that have waited too long.
    pub(super) fn end_waits_for_links(&mut self) {
        let now = self.config.clock.now();
        let over = self.jobs.iter_mut();
        let over = over.filter_map(|(id, entry)| entry.fresh.end_if_over(now).then_some(*id));
        for id in over.collect::<Vec<_>>() {
            info!(%id, "no fresh link has come");
            self.announce(id);
        }
    }

    /// Adds links. Those that may be for a job that waits are looked at first,
    /// in a task of their own.
    pub(super) async fn add_all(&mut self, adds: Adds) {
        let mut looks = JoinSet::new();
        for (index, adding) in adds.requests().iter().enumerate() {
            let Some((link, jobs)) = self.who_waits_for(adding) else {
                continue;
            };
            let look = Look::new(self.engine.clone(), link);
            looks.spawn(async move { (index, look.all_of(jobs).await) });
        }
        if looks.is_empty() {
            return self.add_judged(adds, Found::new()).await;
        }
        let mut closing = self.closing.subscribe();
        let itx = self.itx.clone();
        tokio::spawn(async move {
            let mut found = Found::new();
            let give_up = Instant::now() + LONGEST_LOOK;
            loop {
                tokio::select! {
                    // Dropping `adds` tells the caller that the core stopped.
                    () = raised(&mut closing) => return,
                    look = tokio::time::timeout_at(give_up, looks.join_next()) => match look {
                        Ok(Some(Ok((index, jobs)))) => {
                            found.insert(index, jobs);
                        }
                        // One that crashed has found nothing.
                        Ok(Some(Err(_))) => {}
                        Ok(None) | Err(_) => break,
                    },
                }
            }
            let _ = itx.send(Internal::Fresh(Judged::Adds(adds, found)));
        });
    }

    /// The jobs that wait for a link from the page of this one, the one that
    /// was asked last first. `None` if there are none.
    fn who_waits_for(&self, adding: &Adding) -> Option<(SourceRequest, Vec<Wanted>)> {
        let request = &adding.request;
        // Whoever asks for a format or a torrent wants a download of that.
        if !matches!(adding.torrent, Ok(None)) || request.format.is_some() {
            return None;
        }
        let page = caught::web_link(&request.page.as_ref()?.url)?;
        let now = self.config.clock.now();
        let mut jobs: Vec<(u64, &Entry, Near)> = (self.jobs.values())
            .filter(|entry| entry.removing.is_none())
            .filter_map(|entry| {
                let number = entry.fresh.waits(now)?;
                let opened = page_to_open(&entry.rec, &entry.meta)?;
                Some((number, entry, Near::of(&opened, &page)?))
            })
            .collect();
        let link = parse_link(&request.url).ok()?;
        if jobs.is_empty() || caught::has_final_answer(&link) {
            return None;
        }
        jobs.sort_by_key(|(number, ..)| std::cmp::Reverse(*number));
        let wanted = |(_, entry, near)| self.wanted(entry, Some(near)).ok();
        let jobs = jobs.into_iter().filter_map(wanted).collect();
        let (link, _) = self.cookies.with(link_request(link, &request.headers));
        Some((link, jobs))
    }

    fn wanted(&self, entry: &Entry, near: Option<Near>) -> Result<Wanted, CoreError> {
        let plan = Plan {
            selector: self.selector_of(entry).map_err(CoreError::Failed)?,
            remembered: entry.meta.format.clone(),
            item: entry.meta.item.clone(),
        };
        let (rec, meta) = (&entry.rec, &entry.meta);
        Ok(Wanted::new(rec, meta, &self.media, plan, near))
    }

    /// Adds links of which is known whether a job has waited for them.
    async fn add_judged(&mut self, adds: Adds, mut found: Found) {
        match adds {
            Adds::One(adding, reply) => {
                let jobs = found.remove(&0).unwrap_or_default();
                let added = match self.one_goes_on(&jobs, &adding.request).await {
                    Some(id) => {
                        self.note_more_to_do();
                        self.schedule().await;
                        Ok(Added { id, goes_on: true })
                    }
                    None => (self.add(*adding).await).map(|id| Added { id, goes_on: false }),
                };
                let _ = reply.send(added);
            }
            Adds::Many(adding, reply) => {
                let batch: Batch = self.add_many(adding, &found).await;
                let _ = reply.send(batch);
            }
        }
    }

    /// Goes on with the first of `jobs` that still waits for a link.
    pub(super) async fn one_goes_on(
        &mut self,
        jobs: &[JobId],
        request: &AddRequest,
    ) -> Option<JobId> {
        let now = self.config.clock.now();
        let waits = |id: &&JobId| {
            let entry = self.jobs.get(id).filter(|e| e.removing.is_none());
            entry.is_some_and(|e| e.fresh.waits(now).is_some())
        };
        let id = *jobs.iter().find(waits)?;
        let link = NewLink {
            url: parse_link(&request.url).ok()?,
            headers: request.headers.clone(),
            page: request.page.clone(),
        };
        self.go_on_with(id, link).await.ok()?;
        if request.paused {
            let _ = self.pause(id).await;
        }
        Some(id)
    }

    /// The caller calls `schedule()`.
    async fn go_on_with(&mut self, id: JobId, link: NewLink) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        if offer(&entry.rec, &entry.meta, &entry.fresh).is_none() {
            return Err(NOTHING_TO_DO);
        }
        entry.rec.url = link.url.into();
        entry.rec.headers = link.headers;
        entry.forget_what_was_read();
        if let Some(page) = link.page {
            caught::moved_to(&mut entry.meta, &page);
        }
        info!(%id, "going on with a fresh link");
        // Before the state that says that the job is to run.
        self.save(id, Part::Link).await;
        self.resume(id).await
    }

    /// Looks whether a link that the user has for a job leads to its file, and
    /// goes on with it then.
    pub(super) fn use_link(
        &mut self,
        id: JobId,
        text: &str,
        mut reply: oneshot::Sender<Result<(), CoreError>>,
    ) {
        let (link, job) = match self.link_by_hand(id, text) {
            Ok(found) => found,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let (asked, _) = (self.cookies).with(link_request(link.url.clone(), &link.headers));
        let mut look = Look::new(self.engine.clone(), asked);
        let mut closing = self.closing.subscribe();
        let itx = self.itx.clone();
        tokio::spawn(async move {
            // If it crashes, the caller hears that there is no answer.
            let verdict = tokio::select! {
                verdict = look.is_for(&job) => verdict,
                () = reply.closed() => return,
                () = raised(&mut closing) => return,
            };
            let _ = itx.send(Internal::Fresh(Judged::ByHand(Box::new(ByHand {
                id,
                link,
                verdict,
                reply,
            }))));
        });
    }

    fn link_by_hand(&mut self, id: JobId, text: &str) -> Result<(NewLink, Wanted), CoreError> {
        let url = parse_link(text)?;
        self.visible_mut(id)?;
        let entry = self.jobs.get(&id).ok_or(CoreError::NoSuchJob(id))?;
        if offer(&entry.rec, &entry.meta, &entry.fresh).is_none() {
            return Err(NOTHING_TO_DO);
        }
        if caught::has_final_answer(&url) {
            return Err(CoreError::NotAllowed(
                "a link of this site can't be used for another download",
            ));
        }
        // What came with the old link was for its server.
        let old = Url::parse(&entry.rec.url).ok();
        let is_home = old.is_some_and(|old| old.origin() == url.origin());
        let headers = match is_home {
            true => entry.rec.headers.clone(),
            false => Vec::new(),
        };
        let job = self.wanted(entry, None)?;
        let page = None;
        Ok((NewLink { url, headers, page }, job))
    }

    /// What the looks at links have found out.
    pub(super) async fn judged(&mut self, judged: Judged) {
        if self.shutdown.is_some() {
            return;
        }
        match judged {
            Judged::Adds(adds, found) => self.add_judged(adds, found).await,
            Judged::ByHand(judged) => {
                let ByHand {
                    id,
                    link,
                    verdict,
                    reply,
                } = *judged;
                let result = match verdict {
                    Verdict::Same => {
                        let result = self.go_on_with(id, link).await;
                        self.schedule().await;
                        result
                    }
                    Verdict::Another { found, wanted } => {
                        Err(CoreError::AnotherFile { found, wanted })
                    }
                    Verdict::Failed(failure) => Err(CoreError::Failed(failure)),
                };
                let _ = reply.send(result);
            }
        }
    }
}
