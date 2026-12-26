//! What the rows show beside the jobs themselves: this is where
//! [`crate::row_facts`] meets the jobs.
//!
//! All of it is looked after on the progress tick ([`Actor::look_around`]).
//! What takes time runs in tasks or threads of its own, and the tick picks up
//! what they have found. Nothing here is waited for.

use std::time::Instant;

use allmedia_store::JobId;
use allmedia_thumbs::{Thumb, ThumbRequest};
use tokio::sync::oneshot;

use super::{Actor, Entry, jobs::parse_link};
use crate::{
    CoreError,
    row_facts::{Fetched, picture_failure, picture_request},
};

impl Actor {
    /// Runs on the progress tick.
    pub(super) fn look_around(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let now = Instant::now();
        self.fetch_pictures(now);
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

/// What to fetch for a job that has a picture and doesn't have it here.
fn wanted_picture(entry: &Entry) -> Option<ThumbRequest> {
    if entry.removing.is_some() || entry.row.picture.is_some() {
        return None;
    }
    let link = parse_link(entry.meta.thumbnail.as_deref()?).ok()?;
    let page = parse_link(&entry.rec.url).ok()?;
    Some(picture_request(link, &page, &entry.rec.headers))
}
