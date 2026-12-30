//! Progress of running downloads: the batched event for UIs and the periodic
//! save to the database.

use std::time::Instant;

use allmedia_store::{JobId, JobState, ProgressUpdate};
use tracing::warn;

use super::{Actor, Phase, Run, save::Part};
use crate::{CoreEvent, JobProgress, ranges::share, saved::Saved};

impl Actor {
    /// Tells the UIs what has changed since the last time.
    pub(super) async fn tell(&mut self) {
        self.note_finishing().await;
        self.emit_progress();
        self.end_waits_for_links();
        self.announce_news();
        self.announce_queue();
        self.look_around().await;
    }

    pub(super) fn emit_progress(&mut self) {
        let now = Instant::now();
        let mut batch = Vec::new();
        let mut is_coming_in = false;
        for id in &self.order {
            let Some(entry) = self.jobs.get_mut(id) else {
                continue;
            };
            if entry.removing.is_some() || !entry.is_told {
                continue;
            }
            let Some(Run {
                phase: Phase::Downloading(control),
                ..
            }) = &mut entry.run
            else {
                continue;
            };
            let (p, ranges) = control.watch();
            let speed = entry.meter.sample(now, p.downloaded);
            if entry.row.has_grown(p.downloaded) {
                entry.row.was_sent_on = false;
                is_coming_in = true;
            }
            batch.push(JobProgress {
                id: *id,
                downloaded: p.downloaded,
                total: p.total,
                speed,
                connections: p.connections,
                eta_secs: entry.meter.eta_secs(&p),
                ranges,
            });
        }
        self.torrent_progress(&mut batch);
        if is_coming_in {
            self.row_facts.network.answered();
        }
        if !batch.is_empty() {
            self.emit(CoreEvent::Progress(batch));
        }
    }

    /// Shows the downloads that have everything and are being put together as
    /// [`JobState::Finalizing`].
    pub(super) async fn note_finishing(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let is_finishing = |id: &JobId| {
            let entry = self.jobs.get(id)?;
            let run = entry.run.as_ref().filter(|run| !run.pause_requested)?;
            let Phase::Downloading(control) = &run.phase else {
                return None;
            };
            (entry.removing.is_none()
                && entry.rec.state == JobState::Downloading
                && control.is_finishing())
            .then_some(*id)
        };
        let finishing: Vec<JobId> = self.order.iter().filter_map(is_finishing).collect();
        if finishing.is_empty() {
            return;
        }
        // With the final numbers, and with a record that knows that
        // everything is there: a crash from here on costs only the finish.
        self.save_progress().await;
        for id in finishing {
            self.set_state(id, JobState::Finalizing).await;
        }
    }

    /// Writes running downloads' progress to the database so a crash loses
    /// at most one save interval. A failure is made up for by the next save.
    pub(super) async fn save_progress(&mut self) {
        self.save_torrents().await;
        let mut updates = Vec::new();
        for entry in self.jobs.values_mut() {
            let Some(Run {
                phase: Phase::Downloading(control),
                ..
            }) = &entry.run
            else {
                continue;
            };
            let saved = control.saved();
            let progress = control.progress();
            // Nothing is told yet. Or the server knows no ranges any more and
            // the file is written anew: then what an earlier run saved about
            // it is no longer true, and would make it look like another's.
            if saved.is_none() && (progress.downloaded == 0 || entry.rec.resume.is_none()) {
                continue;
            }
            let total = progress.total.or(entry.rec.total);
            let update = resume_update(total, saved.as_ref());
            entry.rec.total = update.total;
            entry.rec.downloaded = update.downloaded;
            entry.rec.resume.clone_from(&update.resume);
            share(&mut entry.ranges, saved.and_then(|saved| saved.ranges()));
            updates.push((entry.rec.id, update));
        }
        if updates.is_empty() {
            return;
        }
        let ids: Vec<_> = updates.iter().map(|(id, _)| *id).collect();
        if self.unsaved.is_to_wait() {
            for id in ids {
                self.unsaved.put_off(id, Part::Progress);
            }
            return;
        }
        let result = self.store.save_progress(updates).await;
        if let Err(e) = &result {
            warn!("couldn't save progress: {e}");
        }
        for id in ids {
            self.unsaved.note(id, Part::Progress, &result);
        }
    }
}

/// What to save for a job whose download stopped with `saved`. `total` is
/// its size where `saved` does not say.
pub(super) fn resume_update(total: Option<u64>, saved: Option<&Saved>) -> ProgressUpdate {
    match saved {
        Some(saved) => ProgressUpdate {
            total: saved.total().or(total),
            downloaded: saved.downloaded(),
            resume: saved.to_json(),
        },
        // No ranges: the next attempt starts from zero.
        None => ProgressUpdate {
            total,
            downloaded: 0,
            resume: None,
        },
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use allmedia_engine::Segment;
    use allmedia_store::{JobRecord, Store};
    use allmedia_testkit::{Server, ServerConfig, serve};
    use tokio::sync::broadcast;

    use super::*;
    use crate::{CoreConfig, DiskLook, LookAtDisk};

    const JOBS: usize = 50;
    const RANGES: u64 = 16;

    /// As many jobs on their way as there will ever be, each in many ranges.
    struct Running {
        actor: Actor,
        heard: broadcast::Receiver<CoreEvent>,
        /// How often their disk was looked at.
        looks: Arc<AtomicUsize>,
        dir: std::path::PathBuf,
        _server: Server,
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Running {
        async fn new(name: &str, disk_every: Duration) -> Self {
            const PIECE: u64 = 1 << 20;
            const THERE: u64 = 100 << 10;
            let server = serve(ServerConfig {
                // They are to be on their way for as long as this takes.
                chunk_delay: Duration::from_millis(200),
                ..ServerConfig::new((RANGES * PIECE) as usize)
            })
            .await;
            let dir = std::env::temp_dir().join(format!("amd-tick-{name}-{}", std::process::id()));
            let downloads = dir.join("downloads");
            std::fs::create_dir_all(&downloads).unwrap();
            let mut config = CoreConfig::new(&downloads);
            config.database = Some(dir.join("amd.sqlite3"));
            config.max_active = Some(JOBS);
            // Two for each job: the server takes no more at one time. The ranges
            // are there whether a connection is at them or not.
            config.net.max_connections_per_host = 4 * JOBS;
            let looks = Arc::new(AtomicUsize::new(0));
            let look = looks.clone();
            config.watch.disk_every = disk_every;
            config.watch.disk = LookAtDisk::new(move |_| {
                look.fetch_add(1, Ordering::SeqCst);
                Ok(DiskLook {
                    id: "disk".into(),
                    name: None,
                    free: 1 << 40,
                })
            });
            let store = Store::open(&dir.join("amd.sqlite3")).unwrap();
            for i in 0..JOBS {
                let dest = downloads.join(format!("{i}.bin"));
                let part = std::fs::File::create(crate::naming::part_path(&dest)).unwrap();
                part.set_len(RANGES * PIECE).unwrap();
                let segment = |n| Segment {
                    start: n * PIECE,
                    end: (n + 1) * PIECE - 1,
                    downloaded: THERE,
                };
                let segments: Vec<_> = (0..RANGES).map(segment).collect();
                let resume = serde_json::json!({
                    "total": RANGES * PIECE, "etag": "\"v1\"", "last_modified": null,
                    "segments": segments,
                });
                let job = JobRecord {
                    filename: Some(format!("{i}.bin")),
                    dest: Some(dest),
                    total: Some(RANGES * PIECE),
                    downloaded: RANGES * THERE,
                    resume: Some(resume.to_string()),
                    connections: 2,
                    ..JobRecord::new(server.url(), &downloads)
                };
                store.insert_job(job).await.unwrap();
            }
            drop(store);

            let (events, mut heard) = broadcast::channel(4096);
            let mut actor = Actor::load(config, events).await.unwrap();
            actor.schedule().await;
            let mut ready = 0;
            while ready < JOBS {
                tokio::select! {
                    Some(msg) = actor.irx.recv() => actor.internal(msg).await,
                    () = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
                actor.tell().await;
                while let Ok(event) = heard.try_recv() {
                    if let CoreEvent::Progress(batch) = event {
                        let has_all = |p: &&JobProgress| {
                            (p.ranges.as_ref()).is_some_and(|all| all.len() == RANGES as usize)
                        };
                        ready = batch.iter().filter(has_all).count();
                    }
                }
            }
            Self {
                actor,
                heard,
                looks,
                dir,
                _server: server,
            }
        }
    }

    /// ```sh
    /// cargo test --release -p allmedia-core --lib what_a_tick_costs -- --ignored --nocapture
    /// ```
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "a measurement: it has a number to print, and nothing to fail for"]
    async fn what_a_tick_costs() {
        let mut running = Running::new("cost", Duration::from_secs(10)).await;
        let actor = &mut running.actor;
        for (what, is_new) in [("nothing has changed", false), ("every list is new", true)] {
            let mut took = Vec::new();
            for _ in 0..2000 {
                if is_new {
                    for entry in actor.jobs.values_mut() {
                        if let Some(run) = &mut entry.run
                            && let Phase::Downloading(control) = &mut run.phase
                        {
                            control.ranges = None;
                        }
                    }
                }
                let began = Instant::now();
                actor.tell().await;
                took.push(began.elapsed());
            }
            took.sort_unstable();
            println!(
                "a tick with {JOBS} jobs of {RANGES} ranges, {what}: median {:?}, 99 of 100 \
                 under {:?}",
                took[took.len() / 2],
                took[took.len() * 99 / 100],
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_tick_tells_the_progress_once_and_else_only_what_has_changed() {
        // The disk is looked at all the time.
        let mut running = Running::new("events", Duration::ZERO).await;
        let actor = &mut running.actor;
        while running.heard.try_recv().is_ok() {}
        let mut told = 0;
        for tick in 0..200 {
            actor.tell().await;
            let mut progress = 0;
            while let Ok(event) = running.heard.try_recv() {
                match event {
                    CoreEvent::Progress(batch) => {
                        assert_eq!(batch.len(), JOBS);
                        progress += 1;
                    }
                    CoreEvent::Conditions(now) => {
                        assert_eq!(now.disks.len(), 1);
                        told += 1;
                    }
                    other => panic!("nobody asked for this: {other:?}"),
                }
            }
            assert_eq!(progress, 1, "tick {tick}");
            // Lets a look at the disk come back.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let looks = running.looks.load(Ordering::SeqCst);
        assert!(looks > 1, "there was nothing to be quiet about");
        // Those before the first tick told of it too.
        assert!(told <= 1, "{told} for {looks} looks");
    }
}
