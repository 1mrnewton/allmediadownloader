//! Stopping the core: pause what is running, save, then let the run loop end.

use std::time::{Duration, Instant};

use allmedia_store::{JobId, JobState};
use tokio::sync::oneshot;
use tracing::{info, warn};

use super::{Actor, Entry, Phase};
use crate::{CoreError, task::Ended};

/// How long shutdown waits for downloads to flush before giving up. The
/// engine needs up to four seconds to tell a slow disk from one that is gone.
pub(crate) const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// A shutdown that has begun.
pub(super) struct Closing {
    replies: Vec<oneshot::Sender<Result<(), CoreError>>>,
    /// When to stop waiting for downloads.
    pub(super) deadline: Instant,
}

impl Actor {
    pub(super) async fn begin_shutdown(
        &mut self,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        match &mut self.shutdown {
            Some(closing) => closing.replies.extend(reply),
            None => {
                info!("core shutting down");
                self.closing.send_replace(true);
                self.shutdown = Some(Closing {
                    replies: reply.into_iter().collect(),
                    deadline: Instant::now() + self.grace,
                });
                self.stop_torrents();
                for entry in self.jobs.values_mut() {
                    let Some(run) = &mut entry.run else {
                        continue;
                    };
                    match &run.phase {
                        // Its saved state is "probing", which loads as queued.
                        Phase::Probing => {
                            run.task.abort();
                            entry.run = None;
                        }
                        Phase::Starting => {}
                        Phase::Downloading(control) => control.pause(),
                    }
                }
                // Only in case the app is killed while it waits: every
                // download is saved again when it stops, or when time is up.
                self.save_progress().await;
            }
        }
        self.check_shutdown().await;
    }

    /// Downloads didn't stop in time: saves what there is of them and stops
    /// the core.
    pub(super) async fn give_up_waiting(&mut self) {
        self.stop_waiting_for_disks().await;
        if self.done {
            return;
        }
        warn!("shutdown: downloads didn't stop in time; saving what we have");
        let running = self.jobs.values().filter(|e| e.run.is_some()).count();
        self.save_progress().await;
        self.settle_unstopped().await;
        self.finish_shutdown(running).await;
    }

    /// Ends the runs that only wait for a slow disk, as if it were done:
    /// everything is written, and the system brings it to the disk without
    /// the app.
    async fn stop_waiting_for_disks(&mut self) {
        let written = |(id, entry): (&JobId, &Entry)| match &entry.run.as_ref()?.phase {
            Phase::Downloading(control) if control.awaits_disk() => Some((*id, control.saved())),
            _ => None,
        };
        let written: Vec<_> = self.jobs.iter().filter_map(written).collect();
        for (id, saved) in written {
            info!(%id, "the disk is slow; not waiting for it");
            self.finished(id, Ok(Ended::Paused(saved))).await;
        }
    }

    /// Time is up for the downloads that are still running. What the user
    /// asked of them holds all the same: a paused one must not start by
    /// itself next time, and a removed one must not come back.
    pub(super) async fn settle_unstopped(&mut self) {
        self.settle_torrents().await;
        for id in self.order.clone() {
            let Some(entry) = self.jobs.get(&id) else {
                continue;
            };
            let Some(run) = &entry.run else {
                continue;
            };
            if let Some(delete_files) = entry.removing {
                run.task.abort();
                self.purge(id, delete_files, false).await;
            } else if run.pause_requested {
                self.set_state(id, JobState::Paused).await;
            }
        }
    }

    pub(super) async fn check_shutdown(&mut self) {
        let is_idle = !self.has_live_torrents() && self.jobs.values().all(|e| e.run.is_none());
        if !is_idle {
            return;
        }
        if self.shutdown.is_some() {
            self.finish_shutdown(0).await;
        } else {
            self.stands_still().await;
        }
    }

    /// Writes what the database still lacks and answers whoever asked for the
    /// shutdown. `running` downloads had not stopped when the time was up.
    async fn finish_shutdown(&mut self, running: usize) {
        self.end_torrents().await;
        let mut lost = Vec::new();
        match running {
            0 => {}
            1 => lost.push("a download did not stop in time".to_owned()),
            n => lost.push(format!("{n} downloads did not stop in time")),
        }
        // Whenever it was that a write failed: this is the last chance.
        if let Err(e) = self.save_the_rest().await {
            lost.push(e.to_string());
        }
        self.release_the_rest().await;
        for id in self.order.clone() {
            self.drop_work(id).await;
        }
        // Before anybody hears that the core has stopped: the next one may
        // be started on the same file right then.
        self.store.close().await;
        let lost = lost.join("; ");
        if let Some(closing) = self.shutdown.take() {
            for r in closing.replies {
                let _ = r.send(if lost.is_empty() {
                    Ok(())
                } else {
                    Err(CoreError::NotSaved(lost.clone()))
                });
            }
        }
        for entry in self.jobs.values() {
            if let Some(run) = &entry.run {
                run.task.abort();
            }
        }
        self.done = true;
    }
}
