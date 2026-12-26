//! `amd get`: one download through a core of its own.
//!
//! The core's database is a small file for this one download, named after
//! the link and the destination ([`Dest::key`]), so the same command finds
//! its saved progress again, and different downloads in several terminals
//! don't get in each other's way. The file is deleted when the download is
//! complete.
//!
//! The core fixes a job's headers and format when it is added. A small file
//! beside the database remembers which ones those were
//! ([`options_key`]): a command with other ones, a fresh cookie say, takes
//! the place of the unfinished download instead of continuing it.

use std::{
    ffi::OsStr,
    io::{ErrorKind, IsTerminal},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreError, CoreEvent, CoreHandle, DEFAULT_FORMAT, JobId,
    JobProgress, JobState, JobView,
};
use allmedia_extract::Selector;
use tokio::sync::{
    broadcast::{self, error::RecvError, error::TryRecvError},
    mpsc,
};

use crate::{
    Result,
    args::GetArgs,
    dest::{Dest, options_key},
    parse_url, paths, ui,
};

/// How often the status is drawn: in place on a terminal, and as a line of
/// its own.
const DRAW_LIVE: Duration = Duration::from_millis(200);
const DRAW_LINES: Duration = Duration::from_secs(5);
/// How long to wait for the core to close its database.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

pub(crate) async fn get(args: GetArgs) -> Result<()> {
    let url = parse_url(&args.url)?;
    let format = args.format.as_deref().unwrap_or(DEFAULT_FORMAT);
    Selector::parse(format).map_err(|e| format!("invalid format selector `{format}`: {e}"))?;
    let default = match paths::downloads() {
        Some(dir) => dir,
        None => std::env::current_dir()?,
    };
    let dest = Dest::new(&args, &default)?;
    let key = dest.key(url.as_str());
    let database = std::path::absolute(paths::data())?
        .join("cli")
        .join(format!("{key}.sqlite3"));
    if !database.exists() {
        dest.check_free()?;
    }

    let options = Options {
        file: database.with_extension("sqlite3.options"),
        key: options_key(&args.headers, format),
    };

    let mut config = CoreConfig::new(dest.folder());
    config.database = Some(database.clone());
    config.format = format.to_owned();
    config.max_active = 1;
    // Saved work waits for `resume`, so the speed limit is set and the
    // saved progress read before anything runs.
    config.resume_on_start = false;
    if let Some(n) = args.connections {
        config.connections = n;
    }

    let interrupts = interrupts();
    let core = Core::spawn(config).await?;
    let events = core.subscribe();
    let mut run = Run {
        core,
        stopped: false,
        events,
        interrupts,
        dest,
        options,
        // Lines of the log would land in the middle of a status line that
        // redraws in place.
        live: std::io::stderr().is_terminal() && !args.verbose,
        line_open: false,
        last_draw: None,
    };
    let mut request = AddRequest::new(url);
    request.headers = args.headers;
    request.dir = Some(run.dest.folder().to_owned());
    request.filename = run.dest.filename();
    request.replace = args.force;
    // This follows one job. A list fails and says how many items it has.
    request.expand = false;
    let end = run.drive(request, args.limit.unwrap_or(0)).await;
    run.close().await;
    let (keep, result) = match end {
        Ok(End::Nothing(result)) => (false, result),
        Ok(End::Kept(result)) => (true, result),
        Err(e) => (true, Err(e.to_string())),
    };
    wal_is_gone(&database, Instant::now() + CLOSE_WAIT).await;
    if !keep {
        delete_database(&database).await;
    }
    result.map_err(Into::into)
}

/// Every Ctrl-C from now on, as a message.
fn interrupts() -> mpsc::UnboundedReceiver<()> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(
        async move { while tokio::signal::ctrl_c().await.is_ok() && tx.send(()).is_ok() {} },
    );
    rx
}

/// How a run ended: what to tell the user, and whether there is anything in
/// the database that the same command can use next time.
enum End {
    Kept(std::result::Result<(), String>),
    Nothing(std::result::Result<(), String>),
}

impl End {
    fn new(keep: bool, result: std::result::Result<(), String>) -> Self {
        if keep {
            Self::Kept(result)
        } else {
            Self::Nothing(result)
        }
    }
}

/// The headers and format of the job in the database, see [`options_key`].
struct Options {
    /// Named like the database, so it is deleted together with it.
    file: PathBuf,
    key: String,
}

impl Options {
    /// Whether the job in the database was added with these.
    fn same(&self) -> bool {
        std::fs::read_to_string(&self.file).is_ok_and(|saved| saved == self.key)
    }

    fn save(&self) -> std::result::Result<(), String> {
        std::fs::write(&self.file, &self.key)
            .map_err(|e| format!("couldn't write {}: {e}", self.file.display()))
    }
}

struct Run {
    core: CoreHandle,
    /// The core has stopped. Nothing may be asked of it from then on: a
    /// question that arrives while it goes away may never be answered.
    stopped: bool,
    events: broadcast::Receiver<CoreEvent>,
    interrupts: mpsc::UnboundedReceiver<()>,
    dest: Dest,
    options: Options,
    /// The status line redraws in place. If not, it is a new line now and
    /// then.
    live: bool,
    /// The cursor is at the end of a status line.
    line_open: bool,
    last_draw: Option<Instant>,
}

impl Run {
    async fn drive(
        &mut self,
        request: AddRequest,
        limit: u64,
    ) -> std::result::Result<End, CoreError> {
        // 0 is written too: the database remembers the last run's limit.
        self.core.set_speed_limit(limit).await?;

        let old = self.core.list().await?.into_iter().next();
        let same = self.options.same();
        let (mut job, mut saved) = match old {
            // The last run was cut off just before it tidied up.
            Some(job) if same && is_finished(&job) => return Ok(self.finish(&job).await),
            // Also what was out of reach last time: its folder may be back.
            Some(job) if same && job.state.can_resume() && kept(&job) > 0 => {
                self.core.resume(job.id).await?;
                let saved = kept(&job);
                (job, Some(saved))
            }
            // Nothing this command can continue, so it starts afresh, with
            // its own options.
            old => {
                if let Err(e) = self.dest.check_free() {
                    let nothing = old.is_none_or(|job| kept(&job) == 0);
                    return Ok(End::new(!nothing, Err(e)));
                }
                if let Some(job) = old {
                    if !same && kept(&job) > 0 && !is_finished(&job) {
                        eprintln!(
                            "The last run used other headers or another format; \
                             its partial download ({}) is replaced.",
                            of_total(&job)
                        );
                    }
                    // Takes the partial file along, so its name is free.
                    self.core.remove(job.id, false).await?;
                }
                if let Err(e) = self.options.save() {
                    return Ok(End::Nothing(Err(e)));
                }
                let id = self.core.add(request).await?;
                let job = self.find(id).await?;
                (job, None)
            }
        };
        let resuming = saved.is_some();
        let mut announced = false;

        loop {
            let event = tokio::select! {
                Some(()) = self.interrupts.recv() => return Ok(self.stop(job).await),
                event = self.events.recv() => event,
            };
            match event {
                Ok(CoreEvent::Added(v) | CoreEvent::Changed(v)) if v.id == job.id => job = v,
                Ok(CoreEvent::Progress(batch)) => {
                    let Some(p) = batch.iter().find(|p| p.id == job.id) else {
                        continue;
                    };
                    if let Some(before) = saved
                        && let Some(lost) = started_over(before, p)
                    {
                        saved = None;
                        self.say_continuing(&job, before, lost);
                    }
                    if saved.is_none() {
                        self.draw(p);
                    }
                }
                // Too slow for the events: the list has what they said.
                Err(RecvError::Lagged(_)) => job = self.find(job.id).await?,
                Err(RecvError::Closed) => return Err(CoreError::Shutdown),
                Ok(_) => continue,
            }
            match &job.state {
                JobState::Downloading if !resuming && !announced => {
                    announced = true;
                    self.say_downloading(&job);
                }
                JobState::Completed => return Ok(self.finish(&job).await),
                JobState::Failed { reason } => {
                    let reason = reason.clone();
                    return Ok(self.failed(&job, reason).await);
                }
                _ => {}
            }
        }
    }

    async fn find(&self, id: JobId) -> std::result::Result<JobView, CoreError> {
        let jobs = self.core.list().await?;
        jobs.into_iter()
            .find(|j| j.id == id)
            .ok_or(CoreError::NoSuchJob(id))
    }

    /// Ctrl-C: the core pauses the download and saves it. A second Ctrl-C
    /// doesn't wait for that.
    async fn stop(&mut self, mut job: JobView) -> End {
        self.end_line();
        eprintln!("Pausing… (press Ctrl-C again to stop immediately)");
        tokio::select! {
            _ = self.core.shutdown() => self.stopped = true,
            Some(()) = self.interrupts.recv() => {
                eprintln!("Stopped immediately. Run the same command again to resume from the last save.");
                std::process::exit(130);
            }
        }
        // The core's last words about the job.
        loop {
            match self.events.try_recv() {
                Ok(CoreEvent::Added(v) | CoreEvent::Changed(v)) if v.id == job.id => job = v,
                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        match &job.state {
            JobState::Completed => return self.finish(&job).await,
            JobState::Failed { reason } => {
                let reason = reason.clone();
                return self.failed(&job, reason).await;
            }
            _ => {}
        }
        if job.downloaded > 0 {
            eprintln!(
                "Paused at {}. Run the same command again to resume.",
                of_total(&job)
            );
        } else if job.details.out_of_reach.is_some() {
            eprintln!(
                "Stopped. If {} is there with the saved part ({}), \
                 the same command goes on from it.",
                self.dest.folder().display(),
                of_total(&job)
            );
        } else if job.dest.is_none() {
            eprintln!("Cancelled before the download started.");
            return End::Nothing(Ok(()));
        } else if job.state == JobState::Downloading {
            // It didn't stop in time; the core saved what it had.
            eprintln!("Paused. Run the same command again to resume.");
        } else {
            eprintln!("Stopped. Nothing could be kept, so the next run starts over.");
        }
        End::Kept(Ok(()))
    }

    /// The file is complete: put it in its place and forget the job.
    async fn finish(&mut self, job: &JobView) -> End {
        self.end_line();
        let Some(saved) = &job.dest else {
            return End::Nothing(Err("the core didn't say where it saved the file".into()));
        };
        match self.dest.place(saved) {
            Ok(path) => {
                eprintln!("Saved {} ({})", path.display(), ui::bytes(job.downloaded));
                // The database is deleted next; this is for when it can't be.
                self.forget(job.id).await;
                End::Nothing(Ok(()))
            }
            // The record stays, so the same command (with `--force`, say)
            // finishes the move without downloading again.
            Err(e) => End::Kept(Err(e)),
        }
    }

    async fn failed(&mut self, job: &JobView, reason: String) -> End {
        self.end_line();
        let keep = if job.downloaded > 0 {
            eprintln!(
                "Progress kept ({}). Run the same command to retry.",
                of_total(job)
            );
            true
        } else if job.details.out_of_reach.is_some() {
            eprintln!(
                "{} isn't there now, and the saved part ({}) was in it. \
                 If it comes back, run the same command to go on from there.",
                self.dest.folder().display(),
                of_total(job)
            );
            true
        } else {
            // Nothing to continue, so nothing to keep. After Ctrl-C the core
            // has stopped and can't take the partial file away; then the
            // record that names it stays too.
            !self.forget(job.id).await
        };
        End::new(keep, Err(reason))
    }

    /// Takes a job off the core's list, and says whether that worked.
    async fn forget(&self, id: JobId) -> bool {
        !self.stopped && self.core.remove(id, false).await.is_ok()
    }

    /// Stops the core and waits until it has let go of its database.
    async fn close(self) {
        let Self {
            core,
            stopped,
            mut events,
            ..
        } = self;
        if !stopped {
            let _ = core.shutdown().await;
        }
        drop(core);
        // The core holds the other end of the events for as long as it lives.
        let closed = async { while !matches!(events.recv().await, Err(RecvError::Closed)) {} };
        let _ = tokio::time::timeout(CLOSE_WAIT, closed).await;
    }

    fn say_downloading(&mut self, job: &JobView) {
        eprintln!(
            "Downloading {} ({})",
            self.shown(job).display(),
            job.total.map_or("size unknown".into(), ui::bytes)
        );
    }

    /// The core doesn't say whether the engine used the saved part, so
    /// unless it is known to be lost, this says only what is known.
    fn say_continuing(&mut self, job: &JobView, saved: u64, lost: bool) {
        let saved = ui::bytes(saved);
        let path = self.shown(job).display();
        if lost {
            eprintln!("The saved part of {path} ({saved}) can't be used any more; starting over.");
        } else {
            let total = job.total.map_or("size unknown".into(), ui::bytes);
            eprintln!("Downloading {path} ({total}; {saved} saved by the last run)");
        }
    }

    fn shown<'a>(&'a self, job: &'a JobView) -> &'a Path {
        let core = job.dest.as_deref().unwrap_or(Path::new(&job.name));
        self.dest.shown(core)
    }

    fn draw(&mut self, p: &JobProgress) {
        let every = if self.live { DRAW_LIVE } else { DRAW_LINES };
        let now = Instant::now();
        if self
            .last_draw
            .is_some_and(|last| now.duration_since(last) < every)
        {
            return;
        }
        ui::draw(p, self.live);
        self.last_draw = Some(now);
        self.line_open = self.live;
    }

    /// Moves off the status line, so a message doesn't land on it.
    fn end_line(&mut self) {
        if std::mem::take(&mut self.line_open) {
            eprintln!();
        }
    }
}

/// Whether the engine started over instead of going on from the `saved`
/// bytes (the file changed on the server, or the partial file is gone), as
/// far as this first progress tells. Less than `saved` proves it. `false`
/// means only that nothing shows it: a new start can bring more than a small
/// saved part before the first report. `None` while the engine is still
/// getting ready and reports nothing at all.
fn started_over(saved: u64, p: &JobProgress) -> Option<bool> {
    if p.downloaded >= saved {
        Some(false)
    } else if p.downloaded > 0 || p.connections > 0 {
        Some(true)
    } else {
        None
    }
}

/// The core finished this job, and its file is still where it put it.
fn is_finished(job: &JobView) -> bool {
    job.state == JobState::Completed && job.dest.as_ref().is_some_and(|d| d.is_file())
}

/// The bytes the job has, or had when its folder was last there.
fn kept(job: &JobView) -> u64 {
    match job.downloaded {
        0 => job.details.out_of_reach.unwrap_or(0),
        bytes => bytes,
    }
}

/// [`kept`] in words.
fn of_total(job: &JobView) -> String {
    let done = ui::bytes(kept(job));
    match job.total {
        Some(t) => format!("{done} of {}", ui::bytes(t)),
        None => done,
    }
}

/// Waits until SQLite has removed its write-ahead log, the last step of
/// closing the database. A process that ends before that leaves the log.
async fn wal_is_gone(database: &Path, deadline: Instant) {
    let mut wal = database.as_os_str().to_owned();
    wal.push("-wal");
    while Path::new(&wal).exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Deletes the closed database and everything SQLite, the store and this
/// file keep beside it (`-wal`, `-shm`, the lock file, the options).
async fn delete_database(database: &Path) {
    let deadline = Instant::now() + CLOSE_WAIT;
    for path in database_files(database) {
        // Windows refuses while another program (a virus scanner, mostly)
        // has the file open.
        while let Err(e) = std::fs::remove_file(&path) {
            if e.kind() == ErrorKind::NotFound {
                break;
            }
            if Instant::now() >= deadline {
                eprintln!("Note: couldn't delete {}: {e}", path.display());
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn database_files(database: &Path) -> Vec<PathBuf> {
    let name = database.file_name().and_then(OsStr::to_str);
    let folder = database.parent().map(std::fs::read_dir);
    let (Some(name), Some(Ok(entries))) = (name, folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(name))
        .map(|e| e.path())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_progress_can_prove_a_new_start() {
        let lost = |downloaded, connections| {
            let p = JobProgress {
                id: allmedia_core::JobId::new(),
                downloaded,
                total: Some(1000),
                speed: 0,
                connections,
                eta_secs: None,
            };
            started_over(400, &p)
        };
        assert_eq!(lost(0, 0), None, "the engine isn't ready yet");
        assert_eq!(lost(400, 0), Some(false));
        assert_eq!(lost(450, 2), Some(false));
        assert_eq!(lost(0, 2), Some(true));
        assert_eq!(lost(100, 0), Some(true));
    }
}
