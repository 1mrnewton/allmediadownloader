//! Everything stands still for a moment, in which the app may end or not.
//!
//! It is like the time outside of the user's schedule (`is_out_of_time`), and
//! holds for every job. What ran goes back in its queue, since no user has asked
//! for the pause, and `schedule` starts nothing. So nothing is to be undone if
//! the app is cut off meanwhile.

use tokio::sync::oneshot;
use tracing::info;

use super::{Actor, Phase};
use crate::CoreError;
use allmedia_store::JobState;

pub(super) type Reply = oneshot::Sender<Result<(), CoreError>>;

impl Actor {
    pub(super) async fn stand_still(&mut self, reply: Reply) {
        info!("everything stands still");
        self.still.get_or_insert_default().push(reply);
        for id in self.order.clone() {
            if self.still_torrent(id) {
                continue;
            }
            let Some(entry) = self.jobs.get_mut(&id) else {
                continue;
            };
            let Some(run) = &mut entry.run else {
                continue;
            };
            match &run.phase {
                // What the user has asked of it was done at once.
                Phase::Probing => {
                    run.task.abort();
                    entry.run = None;
                    self.set_state(id, JobState::Queued).await;
                }
                // It is stopped as soon as it can be: see `Internal::Started`.
                Phase::Starting => {}
                Phase::Downloading(control) => control.pause(),
            }
        }
        // Each is saved again when it stops. This is for those that take long.
        self.save_progress().await;
        self.check_shutdown().await;
    }

    /// Nothing runs any more. Tells whoever waits for that.
    pub(super) async fn stands_still(&mut self) {
        let Some(waiting) = self.still.as_mut().map(std::mem::take) else {
            return;
        };
        if waiting.is_empty() {
            return;
        }
        let saved = self.save_the_rest().await;
        for reply in waiting {
            let saved = saved.as_ref().map_err(ToString::to_string);
            let _ = reply.send(saved.copied().map_err(CoreError::NotSaved));
        }
    }

    pub(super) async fn go_on(&mut self) {
        if self.still.take().is_some() {
            info!("everything goes on");
            self.send_again().await;
            self.schedule().await;
        }
    }
}
