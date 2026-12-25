//! Stopping the core: pause what is running, save, then let the run loop end.

use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use tracing::info;

use super::{Actor, Phase};

/// How long shutdown waits for downloads to flush before giving up.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

impl Actor {
    pub(super) async fn begin_shutdown(&mut self, reply: Option<oneshot::Sender<()>>) {
        match &mut self.shutdown {
            Some((replies, _)) => replies.extend(reply),
            None => {
                info!("core shutting down");
                self.shutdown =
                    Some((reply.into_iter().collect(), Instant::now() + SHUTDOWN_GRACE));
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
            }
        }
        self.save_progress().await;
        self.check_shutdown();
    }

    pub(super) fn check_shutdown(&mut self) {
        if self.shutdown.is_some() && self.jobs.values().all(|e| e.run.is_none()) {
            self.finish_shutdown();
        }
    }

    pub(super) fn finish_shutdown(&mut self) {
        if let Some((replies, _)) = self.shutdown.take() {
            for r in replies {
                let _ = r.send(());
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
