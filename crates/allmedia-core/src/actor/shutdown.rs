//! Stopping the core: pause what is running, save, then let the run loop end.

use std::time::{Duration, Instant};

use allmedia_store::{JobState, StoreError};
use tokio::sync::oneshot;
use tracing::{info, warn};

use super::{Actor, Phase};
use crate::CoreError;

/// How long shutdown waits for downloads to flush before giving up.
pub(super) const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// A shutdown that has begun.
pub(super) struct Closing {
    replies: Vec<oneshot::Sender<Result<(), CoreError>>>,
    /// When to stop waiting for downloads.
    pub(super) deadline: Instant,
}

/// Remembers that something could not be saved while the core was closing:
/// nothing comes after to make up for it.
#[derive(Default)]
pub(super) struct LastWrites {
    closing: bool,
    failed: Option<String>,
}

impl LastWrites {
    pub(super) fn failed(&mut self, e: &StoreError) {
        if self.closing {
            self.failed.get_or_insert_with(|| e.to_string());
        }
    }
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
                self.last_writes.closing = true;
                self.shutdown = Some(Closing {
                    replies: reply.into_iter().collect(),
                    deadline: Instant::now() + self.grace,
                });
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
                let _ = self.save_progress().await;
            }
        }
        self.check_shutdown();
    }

    /// Downloads didn't stop in time: saves what there is of them and stops
    /// the core.
    pub(super) async fn give_up_waiting(&mut self) {
        warn!("shutdown: downloads didn't stop in time; saving what we have");
        let running = self.jobs.values().filter(|e| e.run.is_some()).count();
        if let Err(e) = self.save_progress().await {
            self.last_writes.failed(&e);
        }
        self.settle_unstopped().await;
        self.finish_shutdown(running);
    }

    /// Time is up for the downloads that are still running. What the user
    /// asked of them holds all the same: a paused one must not start by
    /// itself next time, and a removed one must not come back.
    pub(super) async fn settle_unstopped(&mut self) {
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

    pub(super) fn check_shutdown(&mut self) {
        if self.shutdown.is_some() && self.jobs.values().all(|e| e.run.is_none()) {
            self.finish_shutdown(0);
        }
    }

    /// Answers whoever asked for the shutdown. `running` downloads had not
    /// stopped when the time was up.
    fn finish_shutdown(&mut self, running: usize) {
        let mut lost = Vec::new();
        match running {
            0 => {}
            1 => lost.push("a download did not stop in time".to_owned()),
            n => lost.push(format!("{n} downloads did not stop in time")),
        }
        lost.extend(self.last_writes.failed.take());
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
