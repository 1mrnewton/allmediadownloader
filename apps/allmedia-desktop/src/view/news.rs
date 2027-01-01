//! What [`crate::notices`] is told of the downloads, and what it asks about
//! them.

use allmedia_core::{CoreHandle, JobId, JobState, JobView, Settings};
use gpui::{Context, EventEmitter};

use super::MainView;
use crate::{
    notices::{Failure, News},
    tray,
};

impl EventEmitter<News> for MainView {}

impl MainView {
    /// Tells that the user adds a download here or has one go on. Each way to do
    /// that says so, and before it asks the core: see [`News::UserHasMore`]. To
    /// answer for one that waits for a choice is none of them, for as long as
    /// one waits not everything has finished.
    pub(super) fn user_has_more(&self, cx: &mut Context<Self>) {
        cx.emit(News::UserHasMore);
    }

    pub(crate) fn core(&self) -> CoreHandle {
        self.core.clone()
    }

    pub(crate) fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Whether something comes in, or is put together.
    pub(crate) fn comes_in(&self) -> bool {
        tray::comes_in(self.list.rows())
    }

    /// Whether a download may be complete in a moment: one that runs, or one
    /// that waits only for its turn.
    pub(crate) fn may_finish_soon(&self) -> bool {
        let mut jobs = self.list.rows().iter().map(|row| &row.job);
        let is_next = |job: &JobView| job.state == JobState::Queued && !job.details.scheduled;
        jobs.any(|job| job.state.is_active() || is_next(job))
    }

    /// The name of a download as the list shows it, and its size.
    pub(crate) fn ended(&self, id: JobId) -> Option<(String, u64)> {
        let row = self.list.get(id)?;
        let size = row.job.total.unwrap_or(row.job.downloaded);
        Some((row.name().into_owned(), size))
    }

    /// What there is to say of a download that has failed. `None` if it is
    /// removed, goes on, or waits for the network.
    pub(crate) fn failure_of(&self, id: JobId) -> Option<Failure> {
        let row = self.list.get(id)?;
        let details = &row.job.details;
        if details.waits_for_network {
            return None;
        }
        Some(Failure {
            name: row.name().into_owned(),
            reason: row.failure_message(&self.surroundings())?,
            may_be_network: details.facts.unreached.is_some(),
        })
    }
}
