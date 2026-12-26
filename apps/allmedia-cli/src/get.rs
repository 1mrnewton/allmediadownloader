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
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreError, CoreEvent, CoreHandle, DEFAULT_FORMAT, JobId,
    JobProgress, JobState, JobView, Url,
};
use tokio::sync::{
    broadcast::{self, error::RecvError, error::TryRecvError},
    mpsc,
};

use crate::{
    Result,
    args::GetArgs,
    dest::{Dest, options_key},
    failure::{self, Failed, Left},
    paths,
    stop::{Stop, interrupts},
    ui::{self, Screen},
    wait::{Flow, Look},
};

/// How often the status is drawn: in place on a terminal, and as a line of
/// its own.
const DRAW_LIVE: Duration = Duration::from_millis(200);
const DRAW_LINES: Duration = Duration::from_secs(5);
/// How long to wait for the core to close its database.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

pub(crate) async fn get(url: Url, args: GetArgs) -> Result<()> {
    let format = args.format.as_deref().unwrap_or(DEFAULT_FORMAT);
    let default = match paths::downloads() {
        Some(dir) => dir,
        None => std::env::current_dir()
            .map_err(|e| Stop::failed(format!("the current folder can't be used: {e}")))?,
    };
    let dest = Dest::new(&args, &default).map_err(Stop::failed)?;
    let key = dest.key(url.as_str());
    let database = std::path::absolute(paths::records())
        .map_err(|e| Stop::failed(format!("the data folder can't be used: {e}")))?
        .join(format!("{key}.sqlite3"));
    if !database.exists() {
        dest.check_free().map_err(Stop::failed)?;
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
        // The app opens no more than this to one server for all its downloads
        // together. Here there is one download, and the user said how many.
        let per_host = &mut config.net.max_connections_per_host;
        *per_host = n.max(*per_host);
    }

    let interrupts = interrupts()?;
    let mut screen = Screen::new(args.verbose);
    let look = Look::start(&mut screen);
    let core = Core::spawn(config).await?;
    let events = core.subscribe();
    let limit = args.limit.unwrap_or(0);
    let mut run = Run {
        had_folder: dest.folder().is_dir(),
        core,
        stopped: false,
        unsaved: None,
        events,
        interrupts,
        dest,
        options,
        screen,
        look,
        flow: Flow::new(limit),
        had_data: false,
        last_draw: None,
    };
    let mut request = AddRequest::new(url);
    request.headers = args.headers;
    request.dir = Some(run.dest.folder().to_owned());
    request.filename = run.dest.filename();
    request.replace = args.force;
    // This follows one job. A list fails and says how many items it has.
    request.expand = false;
    let end = run.drive(request, limit).await;
    run.close().await;
    let (keep, result) = match end {
        Ok(End::Nothing(result)) => (false, result),
        Ok(End::Kept(result)) => (true, result),
        Err(e) => (true, Err(e.into())),
    };
    wal_is_gone(&database, Instant::now() + CLOSE_WAIT).await;
    if !keep {
        delete_database(&database).await;
    }
    result
}

/// How a run ended, and whether there is anything in the database that the
/// same command can use next time.
enum End {
    Kept(Result<()>),
    Nothing(Result<()>),
}

impl End {
    fn new(keep: bool, result: Result<()>) -> Self {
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

    fn save(&self) -> Result<()> {
        std::fs::write(&self.file, &self.key)
            .map_err(|e| Stop::failed(format!("couldn't write {}: {e}", self.file.display())))
    }
}

struct Run {
    core: CoreHandle,
    /// The core has stopped. Nothing may be asked of it from then on: a
    /// question that arrives while it goes away may never be answered.
    stopped: bool,
    /// Why the core couldn't save the download when it stopped.
    unsaved: Option<String>,
    events: broadcast::Receiver<CoreEvent>,
    interrupts: mpsc::UnboundedReceiver<()>,
    dest: Dest,
    options: Options,
    screen: Screen,
    look: Look,
    flow: Flow,
    /// Some of the file was there, now or from an earlier run.
    had_data: bool,
    /// The folder to save into was there at some time. One that isn't is
    /// made when the download starts.
    had_folder: bool,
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
            Some(job) if same && job.state.can_resume() && failure::saved(&job) > 0 => {
                self.core.resume(job.id).await?;
                self.had_data = true;
                let saved = failure::saved(&job);
                (job, Some(saved))
            }
            // Nothing this command can continue, so it starts afresh, with
            // its own options.
            old => {
                if let Err(e) = self.dest.check_free() {
                    let nothing = old.is_none_or(|job| failure::saved(&job) == 0);
                    return Ok(End::new(!nothing, Err(Stop::failed(e))));
                }
                if let Some(job) = old {
                    if !same && failure::saved(&job) > 0 && !is_finished(&job) {
                        self.screen.say(format_args!(
                            "The last run used other headers or another format; \
                             its partial download ({}) is replaced.",
                            of_total(&job)
                        ));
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
        // What is behind the link is known, and has been said.
        let mut announced = false;

        loop {
            let event = tokio::select! {
                Some(()) = self.interrupts.recv() => return Ok(self.stop(job).await),
                event = self.events.recv() => event,
                () = self.look.goes_on(), if !announced => {
                    self.look.tell(&mut self.screen);
                    continue;
                }
            };
            match event {
                Ok(CoreEvent::Added(v) | CoreEvent::Changed(v)) if v.id == job.id => job = v,
                Ok(CoreEvent::Progress(batch)) => {
                    let Some(p) = batch.iter().find(|p| p.id == job.id) else {
                        continue;
                    };
                    self.had_data |= p.downloaded > 0;
                    self.had_folder |= p.downloaded > 0;
                    if let Some(before) = saved
                        && let Some(lost) = started_over(before, p)
                    {
                        saved = None;
                        announced = true;
                        self.say_continuing(&job, before, lost);
                    }
                    if saved.is_none() {
                        self.draw(p, &job.state);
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
        self.screen
            .say("Pausing… (press Ctrl-C again to stop immediately)");
        let answer = tokio::select! {
            answer = self.core.shutdown() => answer,
            Some(()) = self.interrupts.recv() => {
                self.screen.say(
                    "Stopped immediately. The same command goes on from the last save, \
                     if there is one.",
                );
                std::process::exit(130);
            }
        };
        self.has_stopped(answer);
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
                return self.failed(&job, reason).await;
            }
            _ => {}
        }
        if job.dest.is_none() {
            self.screen.say("Cancelled before the download started.");
            return End::Nothing(Err(Stop::Interrupted));
        }
        // A run that is stopped before it gets to its file doesn't look for it.
        let left = Left::of(&job, self.dest.folder());
        // It didn't stop in time, so it may have written more than it says.
        let was_running = job.state == JobState::Downloading;
        match &self.unsaved {
            unsaved if left == Left::Away => {
                let next = failure::away(&job, unsaved.as_deref());
                let folder = self.dest.folder().display();
                self.screen.say(format_args!(
                    "Stopped. The folder {folder} isn't there now. {next}"
                ));
            }
            // It went away in the middle of the download, and what was
            // downloaded with it.
            _ if left == Left::Nothing && self.had_folder && !self.dest.folder().is_dir() => {
                let folder = self.dest.folder().display();
                self.screen.say(format_args!(
                    "Stopped. The folder {folder} is gone, so nothing could be kept, and the \
                     same command starts over. If the folder is on a disk that is not \
                     connected, connect that first."
                ));
            }
            Some(why) if left == Left::There || was_running => self.screen.say(format_args!(
                "Stopped at {}, but the progress couldn't be saved: {why}. \
                 The next run may start over.",
                of_total(&job)
            )),
            None if left == Left::There => self.screen.say(format_args!(
                "Paused at {}. Run the same command again to resume.",
                of_total(&job)
            )),
            _ => self
                .screen
                .say("Stopped. Nothing could be kept, so the next run starts over."),
        }
        End::Kept(Err(Stop::Interrupted))
    }

    /// The file is complete: put it in its place and forget the job.
    async fn finish(&mut self, job: &JobView) -> End {
        let Some(saved) = &job.dest else {
            let why = "the core didn't say where it saved the file";
            return End::Nothing(Err(Stop::failed(why)));
        };
        match self.dest.place(saved) {
            Ok(path) => {
                let size = ui::bytes(job.downloaded);
                self.screen
                    .say(format_args!("Saved {} ({size})", path.display()));
                // The database is deleted next; this is for when it can't be.
                self.forget(job.id).await;
                End::Nothing(Ok(()))
            }
            // The record stays, so the same command (with `--force`, say)
            // finishes the move without downloading again.
            Err(e) => End::Kept(Err(Stop::failed(e))),
        }
    }

    async fn failed(&mut self, job: &JobView, reason: &str) -> End {
        let mut failed = self.explain(job, reason);
        if failed.keep {
            // Only a core that has stopped tells whether the progress is
            // saved.
            self.shut_down().await;
            failed = self.explain(job, reason);
        }
        // Nothing to continue, so nothing to keep. After Ctrl-C the core has
        // stopped and can't take the partial file away; then the record that
        // names it stays too.
        let keep = failed.keep || !self.forget(job.id).await;
        End::new(keep, Err(failed.stop))
    }

    fn explain(&self, job: &JobView, reason: &str) -> Failed {
        let folder = self.dest.folder();
        failure::explain(job, reason, self.had_data, folder, self.unsaved.as_deref())
    }

    /// Stops the core, unless it has stopped already.
    async fn shut_down(&mut self) {
        if !self.stopped {
            let answer = self.core.shutdown().await;
            self.has_stopped(answer);
        }
    }

    /// Keeps what the core said when it stopped.
    fn has_stopped(&mut self, answer: std::result::Result<(), CoreError>) {
        self.stopped = true;
        self.unsaved = answer.err().map(|e| failure::core_words(&e));
    }

    /// Takes a job off the core's list, and says whether that worked.
    async fn forget(&self, id: JobId) -> bool {
        !self.stopped && self.core.remove(id, false).await.is_ok()
    }

    /// Stops the core and waits until it has let go of its database.
    async fn close(mut self) {
        // What it says now changes nothing: nothing was promised.
        self.shut_down().await;
        let Self {
            core, mut events, ..
        } = self;
        drop(core);
        // The core holds the other end of the events for as long as it lives.
        let closed = async { while !matches!(events.recv().await, Err(RecvError::Closed)) {} };
        let _ = tokio::time::timeout(CLOSE_WAIT, closed).await;
    }

    fn say_downloading(&mut self, job: &JobView) {
        let path = self.dest.shown(core_path(job)).display();
        let total = job.total.map_or("size unknown".into(), ui::bytes);
        self.screen
            .say(format_args!("Downloading {path} ({total})"));
    }

    /// The core doesn't say whether the engine used the saved part, so
    /// unless it is known to be lost, this says only what is known.
    fn say_continuing(&mut self, job: &JobView, saved: u64, lost: bool) {
        let saved = ui::bytes(saved);
        let path = self.dest.shown(core_path(job)).display();
        if lost {
            self.screen.say(format_args!(
                "The saved part of {path} ({saved}) can't be used any more; starting over."
            ));
        } else {
            let total = job.total.map_or("size unknown".into(), ui::bytes);
            self.screen.say(format_args!(
                "Downloading {path} ({total}; {saved} saved by the last run)"
            ));
        }
    }

    fn draw(&mut self, p: &JobProgress, state: &JobState) {
        let now = Instant::now();
        let silence = self.flow.silence(p, now);
        let live = self.screen.is_live();
        let every = if live { DRAW_LIVE } else { DRAW_LINES };
        if self
            .last_draw
            .is_some_and(|last| now.duration_since(last) < every)
        {
            return;
        }
        self.last_draw = Some(now);
        let amount = ui::amount(p);
        if *state == JobState::Finalizing {
            // Everything is there, so nothing arrives any more.
            self.screen
                .passing(format_args!("{amount}  putting the file together…"));
        } else if let Some(silence) = silence {
            self.screen.passing(format_args!("{amount}  {silence}"));
        } else {
            self.screen.lasting(ui::status(p));
        }
    }
}

/// Where the core puts the file, or as much of that as is known.
fn core_path(job: &JobView) -> &Path {
    job.dest.as_deref().unwrap_or(Path::new(&job.name))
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

fn of_total(job: &JobView) -> String {
    ui::of_total(failure::saved(job), job.total)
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
                ui::message(format_args!(
                    "Note: couldn't delete {}: {}",
                    path.display(),
                    failure::plain(&e.to_string())
                ));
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
