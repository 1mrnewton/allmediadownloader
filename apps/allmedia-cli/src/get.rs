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
    path::Path,
    time::{Duration, Instant},
};

use allmedia_core::{
    AddRequest, CoreConfig, CoreError, CoreEvent, DEFAULT_FORMAT, JobProgress, JobState, JobView,
    Url,
};

use crate::{
    Result,
    args::GetArgs,
    dest::{Dest, options_key},
    failure::{self, Failed, Left},
    paths,
    record::{self, Record},
    session::{Front, Next, Session},
    stop::{Stop, interrupts},
    ui::{self, Screen},
    wait::{Flow, Look},
};

/// How often the status is drawn: in place on a terminal, and as a line of
/// its own.
const DRAW_LIVE: Duration = Duration::from_millis(200);
const DRAW_LINES: Duration = Duration::from_secs(5);

/// The note that holds the headers and format of the job in the database, see
/// [`options_key`].
const OPTIONS: &str = "options";

pub(crate) async fn get(url: Url, args: GetArgs) -> Result<()> {
    let default = match paths::downloads() {
        Some(dir) => dir,
        None => std::env::current_dir()
            .map_err(|e| Stop::failed(format!("the current folder can't be used: {e}")))?,
    };
    let dest = Dest::new(&args, &default).map_err(Stop::failed)?;
    let record = Record::new(&dest.key(url.as_str()))?;
    if !record.exists() {
        dest.check_free().map_err(Stop::failed)?;
    }
    let interrupts = interrupts()?;
    let mut screen = Screen::new(args.verbose);
    let mut front = Front {
        look: Look::start(&mut screen),
        screen,
        interrupts,
    };
    let command = Command {
        url,
        args,
        dest,
        record,
    };
    match command.run(&mut front).await {
        Err(e) if record::is_damaged(&e) => {}
        Err(e) => return Err(command.record.trouble(e)),
        Ok(result) => return result,
    }
    let aside = command.record.set_aside()?;
    // Its partial file isn't touched: only the record knew which one it was.
    front.screen.say(format_args!(
        "The record of the last run is damaged and can't be used; it is now {}. \
         The download starts over. If that run left a partial file (.amdpart), \
         it can be deleted.",
        aside.display()
    ));
    front.look = Look::start(&mut front.screen);
    let again = command.run(&mut front).await;
    again.unwrap_or_else(|e| Err(command.record.trouble(e)))
}

/// What the user asked for, and where it is kept.
struct Command {
    url: Url,
    args: GetArgs,
    dest: Dest,
    record: Record,
}

impl Command {
    fn format(&self) -> &str {
        self.args.format.as_deref().unwrap_or(DEFAULT_FORMAT)
    }

    fn config(&self) -> CoreConfig {
        let mut config = CoreConfig::new(self.dest.folder());
        config.database = Some(self.record.database().to_owned());
        config.format = self.format().to_owned();
        config.max_active = 1;
        // Saved work waits for `resume`, so the speed limit is set and the
        // saved progress read before anything runs.
        config.resume_on_start = false;
        if let Some(n) = self.args.connections {
            config.connections = n;
            // The app opens no more than this to one server for all its
            // downloads together. Here there is one download at a time, and
            // the user said how many.
            let per_host = &mut config.net.max_connections_per_host;
            *per_host = n.max(*per_host);
        }
        config
    }

    fn request(&self) -> AddRequest {
        let mut request = AddRequest::new(self.url.clone());
        request.headers = self.args.headers.clone();
        request.dir = Some(self.dest.folder().to_owned());
        request.filename = self.dest.filename();
        request.replace = self.args.force;
        request
    }

    /// One run with a core of its own. An error of the core is not in the
    /// user's words yet; then the record is kept.
    async fn run(&self, front: &mut Front) -> std::result::Result<Result<()>, CoreError> {
        let session = Session::start(self.config(), front).await?;
        let limit = self.args.limit.unwrap_or(0);
        let mut run = Run {
            session,
            dest: &self.dest,
            record: &self.record,
            options: options_key(&self.args.headers, self.format()),
            asked: self.args.format.as_deref(),
            flow: Flow::new(limit),
            had_data: false,
            had_folder: self.dest.folder().is_dir(),
            last_draw: None,
        };
        let mut request = self.request();
        // This follows one job. A list fails and says how many items it has.
        request.expand = false;
        let end = run.drive(request, limit).await;
        run.session.close().await;
        self.record.is_closed().await;
        Ok(match end? {
            End::Nothing(result) => {
                self.record.delete().await;
                result
            }
            End::Kept(result) => result,
        })
    }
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

struct Run<'a> {
    session: Session<'a>,
    dest: &'a Dest,
    record: &'a Record,
    /// Stands for the headers and the format of this command.
    options: String,
    /// The format the user asked for, if any.
    asked: Option<&'a str>,
    flow: Flow,
    /// Some of the file was there, now or from an earlier run.
    had_data: bool,
    /// The folder to save into was there at some time. One that isn't is
    /// made when the download starts.
    had_folder: bool,
    last_draw: Option<Instant>,
}

impl Run<'_> {
    async fn drive(
        &mut self,
        request: AddRequest,
        limit: u64,
    ) -> std::result::Result<End, CoreError> {
        // 0 is written too: the database remembers the last run's limit.
        self.session.core.set_speed_limit(limit).await?;

        let old = self.session.core.list().await?.into_iter().next();
        let options = std::fs::read_to_string(self.record.note(OPTIONS));
        let same = options.is_ok_and(|saved| saved == self.options);
        let (mut job, mut saved) = match old {
            // The last run was cut off just before it tidied up.
            Some(job) if same && is_finished(&job) => return Ok(self.finish(&job).await),
            // Also what was out of reach last time: its folder may be back.
            Some(job) if same && job.state.can_resume() && failure::saved(&job) > 0 => {
                self.session.core.resume(job.id).await?;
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
                        self.session.say(format_args!(
                            "The last run used other headers or another format; \
                             its partial download ({}) is replaced.",
                            of_total(&job)
                        ));
                    }
                    // Takes the partial file along, so its name is free.
                    self.session.core.remove(job.id, false).await?;
                }
                if let Err(e) = self.record.save_note(OPTIONS, &self.options) {
                    return Ok(End::Nothing(Err(e)));
                }
                let id = self.session.core.add(request).await?;
                let job = self.session.find(id).await?;
                (job, None)
            }
        };
        let resuming = saved.is_some();
        // What is behind the link is known, and has been said.
        let mut announced = false;

        loop {
            match self.session.next(!announced).await? {
                Next::Interrupted => return Ok(self.stop(job).await),
                Next::Lagged => job = self.session.find(job.id).await?,
                Next::Event(CoreEvent::Added(v) | CoreEvent::Changed(v)) if v.id == job.id => {
                    job = v;
                }
                Next::Event(CoreEvent::Progress(batch)) => {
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
                Next::Event(_) => continue,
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

    /// Ctrl-C.
    async fn stop(&mut self, mut job: JobView) -> End {
        for event in self.session.pause().await {
            match event {
                CoreEvent::Added(v) | CoreEvent::Changed(v) if v.id == job.id => job = v,
                _ => {}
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
            self.session.say("Cancelled before the download started.");
            return End::Nothing(Err(Stop::Interrupted));
        }
        // A run that is stopped before it gets to its file doesn't look for it.
        let left = Left::of(&job, self.dest.folder());
        // It didn't stop in time, so it may have written more than it says.
        let was_running = job.state == JobState::Downloading;
        let unsaved = self.session.unsaved().map(str::to_owned);
        match unsaved.as_deref() {
            unsaved if left == Left::Away => {
                let next = failure::away(&job, unsaved);
                let folder = self.dest.folder().display();
                self.session.say(format_args!(
                    "Stopped. The folder {folder} isn't there now. {next}"
                ));
            }
            // It went away in the middle of the download, and what was
            // downloaded with it.
            _ if left == Left::Nothing && self.had_folder && !self.dest.folder().is_dir() => {
                let folder = self.dest.folder().display();
                self.session.say(format_args!(
                    "Stopped. The folder {folder} is gone, so nothing could be kept, and the \
                     same command starts over. If the folder is on a disk that is not \
                     connected, connect that first."
                ));
            }
            Some(why) if left == Left::There || was_running => self.session.say(format_args!(
                "Stopped at {}, but the progress couldn't be saved: {why}. \
                 The next run may start over.",
                of_total(&job)
            )),
            None if left == Left::There => self.session.say(format_args!(
                "Paused at {}. Run the same command again to resume.",
                of_total(&job)
            )),
            _ => self
                .session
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
                self.session
                    .say(format_args!("Saved {} ({size})", path.display()));
                if let Some(remark) = self.dest.remark(&path) {
                    self.session.say(remark);
                }
                // The database is deleted next; this is for when it can't be.
                self.session.forget(job.id).await;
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
            self.session.shut_down().await;
            failed = self.explain(job, reason);
        }
        // Nothing to continue, so nothing to keep. After Ctrl-C the core has
        // stopped and can't take the partial file away; then the record that
        // names it stays too.
        let keep = failed.keep || !self.session.forget(job.id).await;
        End::new(keep, Err(failed.stop))
    }

    fn explain(&self, job: &JobView, reason: &str) -> Failed {
        let folder = self.dest.folder();
        failure::explain(job, reason, self.had_data, folder, self.session.unsaved())
    }

    fn say_downloading(&mut self, job: &JobView) {
        let path = self.dest.shown(core_path(job)).display();
        let total = job.total.map_or("size unknown".into(), ui::bytes);
        self.session
            .say(format_args!("Downloading {path} ({total})"));
        if let Some(note) = no_sound(job, self.asked) {
            self.session.say(note);
        }
    }

    /// The core doesn't say whether the engine used the saved part, so
    /// unless it is known to be lost, this says only what is known.
    fn say_continuing(&mut self, job: &JobView, saved: u64, lost: bool) {
        let saved = ui::bytes(saved);
        let path = self.dest.shown(core_path(job)).display();
        if lost {
            self.session.say(format_args!(
                "The saved part of {path} ({saved}) can't be used any more; starting over."
            ));
        } else {
            let total = job.total.map_or("size unknown".into(), ui::bytes);
            self.session.say(format_args!(
                "Downloading {path} ({total}; {saved} saved by the last run)"
            ));
        }
    }

    fn draw(&mut self, p: &JobProgress, state: &JobState) {
        let now = Instant::now();
        let silence = self.flow.silence(p, now);
        let live = self.session.screen().is_live();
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
            self.session
                .screen()
                .passing(format_args!("{amount}  putting the file together…"));
        } else if let Some(silence) = silence {
            self.session
                .screen()
                .passing(format_args!("{amount}  {silence}"));
        } else {
            self.session.screen().lasting(ui::status(p));
        }
    }
}

/// What to say when the format that the user `asked` for is a picture alone.
/// It can be what was wanted, and as easily a number out of the list of
/// `amd info` whose note was overlooked.
fn no_sound(job: &JobView, asked: Option<&str>) -> Option<String> {
    let (asked, label) = (asked?, job.details.format.as_deref()?);
    if !label.ends_with(", no sound") {
        return None;
    }
    // Quotes in it, or a second choice, and it is no longer clear where the
    // sound goes and what the shell makes of that.
    let add = if asked.contains(['/', '\'']) {
        "add `+ba` to the format".to_owned()
    } else {
        format!("use -f '{asked}+ba'")
    };
    Some(format!(
        "Note: this format is the picture alone, so the file will have no sound. \
         If the page has sound, {add} to get both."
    ))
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_picture_alone_is_told_with_the_way_to_the_sound() {
        let mut details = allmedia_core::JobDetails::default();
        details.format = Some("1080p mp4, no sound".into());
        let mut job = JobView {
            id: allmedia_core::JobId::new(),
            url: String::new(),
            name: String::new(),
            dest: None,
            state: JobState::Downloading,
            total: None,
            downloaded: 0,
            created_at: 0,
            details,
        };
        for (asked, how) in [
            ("137", "use -f '137+ba'"),
            ("bv[height<=720]", "use -f 'bv[height<=720]+ba'"),
            ("137/bv", "add `+ba` to the format"),
            ("bv[ext='mp4']", "add `+ba` to the format"),
        ] {
            let note = no_sound(&job, Some(asked)).unwrap();
            assert!(note.contains(" will have no sound. "), "{note}");
            let end = format!("If the page has sound, {how} to get both.");
            assert!(note.ends_with(&end), "{note}");
            assert!(!note.contains('\n'), "one line: {note}");
        }
        // The default takes a silent video only if there is nothing else.
        assert_eq!(no_sound(&job, None), None);
        job.details.format = Some("1080p mp4".into());
        assert_eq!(no_sound(&job, Some("b")), None);
    }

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
