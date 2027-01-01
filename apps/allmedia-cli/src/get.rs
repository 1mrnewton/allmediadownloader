//! `amd get`: one download through a core of its own, or with `--items`
//! several ([`Several`]).
//!
//! The core's database is a small file for this one command, named after the
//! link, the items and the destination ([`Dest::key`]), so the same command
//! finds its saved progress again, and different downloads in several
//! terminals don't get in each other's way. The file is deleted when
//! everything asked for is complete ([`Record`]).
//!
//! The core fixes a job's headers and format when it is added. A small file
//! beside the database remembers which ones those were
//! ([`options_key`]): a command with other ones, a fresh cookie say, takes
//! the place of the unfinished download instead of continuing it.

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
};

use allmedia_core::{
    AddRequest, CoreConfig, CoreEvent, DEFAULT_FORMAT, FailureKind, JobProgress, JobState, JobView,
    LiveFixes, TorrentFile,
};

use crate::{
    Result,
    args::GetArgs,
    dest::{self, Dest, options_key},
    failure::{self, Failed, Left},
    ffmpeg, formats,
    link::Source,
    paths,
    record::Record,
    session::{Answer, Front, Next, Session},
    several::{Several, unfinished},
    stop::{Stop, interrupts},
    torrent,
    ui::{self, Screen, Size},
    wait::{self, Look, Meter},
};

/// The note that holds the headers and format of the job in the database, see
/// [`options_key`].
const OPTIONS: &str = "options";

pub(crate) async fn get(source: Source, args: GetArgs) -> Result<()> {
    if !matches!(source, Source::Link(_))
        && let Some(option) = not_for_a_torrent(&args)
    {
        return Err(Stop::usage(format!("`{option}` doesn't go with a torrent")).with_next(
            "All its files are downloaded, under their own names. --dir says into which folder.",
        ));
    }
    let torrent_ip = paths::torrent_ip().map_err(Stop::usage)?;
    let default = match paths::downloads() {
        Some(dir) => dir,
        None => std::env::current_dir()
            .map_err(|e| Stop::failed(format!("the current folder can't be used: {e}")))?,
    };
    let dest = Dest::new(&args, &default).map_err(Stop::failed)?;
    let record = Record::new(&dest.key(&source.key(), args.items.as_ref()))?;
    let is_new = !record.exists();
    if is_new {
        dest.check_free().map_err(Stop::failed)?;
    }
    let interrupts = interrupts()?;
    let mut screen = Screen::new(args.verbose);
    let folder = record.database().parent().filter(|_| is_new);
    let other = folder.and_then(|dir| unfinished(dir, &dest.key(&source.key(), None)));
    if let Some(items) = other {
        screen.say(format_args!(
            "An earlier run with --items {items} isn't finished. To go on with that one, give \
             the same items."
        ));
    }
    let what = match &source {
        Source::Link(_) => wait::LINK,
        Source::Magnet(_) => wait::MAGNET,
        Source::File(_) => wait::TORRENT,
    };
    let mut front = Front {
        look: Look::start(&mut screen, what),
        screen,
        interrupts,
    };
    let command = Command {
        source,
        args,
        dest,
        record,
        torrent_ip,
    };
    match command.run(&mut front).await {
        // It fails every time, so it would be in the way of the download for
        // good.
        Err(e) if e.is_damaged() => {}
        Err(e) => return Err(command.record.trouble(e)),
        Ok(result) => return result,
    }
    // That a link leads to a torrent is not known yet, but was to the last run.
    let is_torrent =
        !matches!(command.source, Source::Link(_)) || command.record.torrents().is_dir();
    let aside = command.record.set_aside()?;
    // What it left isn't touched: only the record knew which files those are.
    let left = match is_torrent {
        // They have their names already, and the new ones go beside them.
        true => format!(
            "If that run left unfinished files of the torrent in {}, they are still there \
             and can be deleted.",
            command.dest.folder().display()
        ),
        false => "If that run left a partial file (.amdpart), it can be deleted.".to_owned(),
    };
    front.screen.say(format_args!(
        "The record of the last run is damaged and can't be used; it is now {}. \
         The download starts over. {left}",
        aside.display()
    ));
    front.look = Look::start(&mut front.screen, what);
    let again = command.run(&mut front).await;
    again.unwrap_or_else(|e| Err(command.record.trouble(e)))
}

/// The option that says nothing about a torrent, if there is one. How many
/// connections there may be is for each server, and a torrent has none.
fn not_for_a_torrent(args: &GetArgs) -> Option<&'static str> {
    let given = [
        (args.output.is_some(), "--output"),
        (args.format.is_some(), "--format"),
        (args.items.is_some(), "--items"),
        (!args.headers.is_empty(), "--header"),
    ];
    let (_, option) = given.into_iter().find(|(is_given, _)| *is_given)?;
    Some(option)
}

/// What the user asked for, and where it is kept.
pub(crate) struct Command {
    source: Source,
    pub(crate) args: GetArgs,
    pub(crate) dest: Dest,
    pub(crate) record: Record,
    /// Where others can reach a torrent. `None`: at every address.
    torrent_ip: Option<IpAddr>,
}

impl Command {
    /// What it downloads and where to, whichever items it takes.
    pub(crate) fn download(&self) -> String {
        self.dest.key(&self.source.key(), None)
    }

    pub(crate) fn format(&self) -> &str {
        self.args.format.as_deref().unwrap_or(DEFAULT_FORMAT)
    }

    fn config(&self) -> CoreConfig {
        let mut config = CoreConfig::new(self.dest.folder());
        config.database = Some(self.record.database().to_owned());
        // In the folder that all commands share, and the desktop app too.
        config.live_fixes = LiveFixes::built_in(&paths::data());
        // Everything there is a setting for is given, so that none are looked
        // for or kept in a database that is for one command.
        config.format = Some(self.format().to_owned());
        config.max_active = Some(1);
        config.speed_limit = Some(self.limit());
        // Nobody sees one here.
        config.pictures = false;
        // It takes none, and its database is in the folder of the download.
        config.cookies = false;
        // A command that can't do its work says so and ends.
        config.wait_for_network = false;
        // The command says where the file goes, and when.
        config.timetable = false;
        // Saved work waits for `resume`, so the saved progress is read before
        // anything runs.
        config.resume_on_start = false;
        config.ffmpeg_folders = paths::ffmpeg();
        // The command ends with the download, and so does the torrent.
        config.torrents.seeds = false;
        // The other records are in the folder of this one.
        config.torrents.folder = Some(self.record.torrents());
        if let Some(ip) = self.torrent_ip {
            config.torrents.ip = ip;
            if ip.is_loopback() {
                // Nobody out there could reach it.
                config.torrents.dht = Some(false);
            }
        }
        if let Some(n) = self.args.connections {
            config.connections = Some(n);
            // The app opens no more than this to one server for all its
            // downloads together. Here there is one download at a time, and
            // the user said how many.
            let per_host = &mut config.net.max_connections_per_host;
            *per_host = n.max(*per_host);
        }
        config
    }

    /// The speed limit, 0 for none.
    pub(crate) fn limit(&self) -> u64 {
        self.args.limit.unwrap_or(0)
    }

    pub(crate) fn request(&self) -> AddRequest {
        let mut request = match &self.source {
            Source::Link(url) => AddRequest::new(url.clone()),
            Source::Magnet(magnet) => AddRequest::new(magnet.to_string()),
            Source::File(file) => AddRequest::torrent(TorrentFile::Bytes(file.bytes.clone())),
        };
        request.headers = self.args.headers.clone();
        request.dir = Some(self.dest.folder().to_owned());
        request.filename = self.dest.filename();
        request.replace = self.args.force;
        // With a name for one file, or as an item of a list, it is the torrent
        // file itself that is wanted.
        request.open_torrent = request.filename.is_none() && self.args.items.is_none();
        request
    }

    /// One run with a core of its own. An error of the core is not in the
    /// user's words yet; then the record is kept.
    async fn run(&self, front: &mut Front) -> Answer<Result<()>> {
        let mut session = Session::start(self.config(), front).await?;
        let end = match &self.args.items {
            Some(items) => Several::new(self, items, &mut session).drive().await,
            None => self.one(&mut session).await,
        };
        session.close().await;
        self.record.is_closed().await;
        Ok(match end? {
            End::Nothing(result) => {
                self.record.delete().await;
                result
            }
            End::Kept(result) => result,
        })
    }

    /// Downloads what is behind the link, which has to be one file.
    async fn one(&self, session: &mut Session<'_>) -> Answer<End> {
        let mut run = Run {
            session,
            dest: &self.dest,
            record: &self.record,
            options: options_key(&self.args.headers, self.format()),
            asked: self.args.format.as_deref(),
            link: self.request(),
            meter: Meter::new(self.limit()),
            had_data: false,
            had_folder: self.dest.folder().is_dir(),
        };
        let mut request = self.request();
        // This follows one job. A list fails and says how many items it has.
        request.expand = false;
        run.drive(request).await
    }
}

/// How a run ended, and whether there is anything in the database that the
/// same command can use next time.
pub(crate) enum End {
    Kept(Result<()>),
    Nothing(Result<()>),
}

impl End {
    pub(crate) fn new(keep: bool, result: Result<()>) -> Self {
        if keep {
            Self::Kept(result)
        } else {
            Self::Nothing(result)
        }
    }
}

struct Run<'a, 'f> {
    session: &'a mut Session<'f>,
    dest: &'a Dest,
    record: &'a Record,
    /// Stands for the headers and the format of this command.
    options: String,
    /// The format the user asked for, if any.
    asked: Option<&'a str>,
    /// What this command downloads.
    link: AddRequest,
    meter: Meter,
    /// Some of the file was there, now or from an earlier run.
    had_data: bool,
    /// The folder to save into was there at some time. One that isn't is
    /// made when the download starts.
    had_folder: bool,
}

impl Run<'_, '_> {
    async fn drive(&mut self, request: AddRequest) -> Answer<End> {
        let old = self.session.core.list().await?;
        // Before anything is looked up or forgotten.
        if let Some(stop) = still_away(self.session, &old, self.dest, self.record).await? {
            return Ok(End::Kept(Err(stop)));
        }
        let old = old.into_iter().next();
        let options = std::fs::read_to_string(self.record.note(OPTIONS));
        // To a torrent it doesn't matter which options there are now: they only
        // served to get the torrent file, and that is there. To begin anew would
        // leave the files that are complete, and put the others elsewhere.
        let same =
            options.is_ok_and(|saved| saved == self.options) || old.as_ref().is_some_and(has_files);
        let (mut job, mut saved) = match old {
            // The last run was cut off just before it tidied up.
            Some(job) if same && is_finished(&job) => return Ok(self.finish(&job).await),
            // Also what was out of reach last time: its folder may be back.
            // And a torrent that has downloaded nothing yet: its files have
            // their names from the start.
            Some(job)
                if same
                    && job.state.can_resume()
                    && (failure::may_have_some(&job) || has_files(&job)) =>
            {
                self.session.core.resume(job.id).await?;
                let saved = Some(failure::saved(&job)).filter(|bytes| *bytes > 0);
                self.had_data = saved.is_some();
                (job, saved)
            }
            // Nothing this command can continue, so it starts afresh, with
            // its own options.
            old => {
                if let Err(e) = self.dest.check_free() {
                    let keep = old.is_some_and(|job| failure::may_have_some(&job));
                    return Ok(End::new(keep, Err(Stop::failed(e))));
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
                    self.session.remove(&job).await?;
                }
                let noted = (self.record.save_note(OPTIONS, &self.options))
                    .and_then(|()| self.record.note_disk(self.dest.folder()));
                if let Err(e) = noted {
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
            let looking = !announced && !torrent::is_checking(job.details.torrent.as_ref());
            match self.session.next(looking).await? {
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
                    let torrent = job.details.torrent.as_ref();
                    if let Some(before) = saved
                        && let Some(lost) = match torrent {
                            Some(torrent) => torrent::started_over(torrent, p),
                            None => started_over(before, p),
                        }
                    {
                        saved = None;
                        announced = true;
                        self.say_continuing(&job, before, lost);
                    }
                    let is_told = match torrent::is_checking(torrent) {
                        // Of a new torrent there are no files to look at.
                        true => self.had_data,
                        false => saved.is_none(),
                    };
                    if is_told {
                        let by = self.session.core.limited();
                        self.meter
                            .draw(self.session.screen(), by.as_ref(), "", p, &job);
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
                let next = failure::away(&job, self.dest.folder(), unsaved);
                self.session.say(format_args!("Stopped. {next}"));
            }
            // It went away in the middle of the download, and what was
            // downloaded with it.
            _ if left == Left::Nothing && self.had_folder && !self.dest.folder().is_dir() => {
                let gone = failure::away_with_nothing(self.dest.folder());
                self.session.say(format_args!("Stopped. {gone}"));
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
            None if has_files(&job) => self.session.say(
                "Stopped before anything was downloaded. Run the same command again to go on.",
            ),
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
            Ok(placed) => {
                let size = size_of(job, Size::Exact(job.downloaded));
                self.session
                    .say(format_args!("Saved {} ({size})", placed.path.display()));
                if job.details.torrent.is_some() {
                    self.session.forget(job).await;
                    return End::Nothing(Ok(()));
                }
                if let Some(note) = placed.note() {
                    self.session.say(note);
                }
                if let Some(remark) = self.dest.remark(&placed.path) {
                    self.session.say(remark);
                }
                // The database is deleted next; this is for when it can't be.
                self.session.forget(job).await;
                End::Nothing(Ok(()))
            }
            // The record stays, so the same command (with `--force`, say)
            // finishes the move without downloading again.
            Err(e) => {
                let stop = Stop::failed(e);
                End::Kept(Err(match dest::is_gone(saved) {
                    true => stop.with_next(failure::file_went_away(self.dest.folder())),
                    false => stop,
                }))
            }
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
        let keep = failed.keep || !self.session.forget(job).await;
        let mut stop = failed.stop;
        if job.details.failure == Some(FailureKind::NeedsFfmpeg) {
            let failed = &job.details.format_ids;
            let advice = ffmpeg::advice(self.link.clone(), self.asked, failed);
            stop = tokio::select! {
                advice = advice => stop.with_first(advice),
                Some(()) = self.session.front.interrupts.recv() => stop.with_first(ffmpeg::HOW),
            };
        } else if let Some(asked) = self.asked.filter(|_| formats::is_no_match(reason)) {
            let advice = formats::advice(self.link.clone(), asked);
            stop = tokio::select! {
                advice = advice => stop.with_first(advice),
                Some(()) = self.session.front.interrupts.recv() => {
                    stop.with_first(formats::LISTED)
                }
            };
        }
        End::new(keep, Err(stop))
    }

    fn explain(&self, job: &JobView, reason: &str) -> Failed {
        let folder = self.dest.folder();
        failure::explain(job, reason, self.had_data, folder, self.session.unsaved())
    }

    fn say_downloading(&mut self, job: &JobView) {
        let words = downloading(job, self.dest, None);
        self.session.say(ui::sentence_start(&words));
        if let Some(missing) = ui::left_out(&job.details.left_out) {
            self.session.say(format_args!("{missing}."));
        }
        if let Some(note) = no_sound(job, self.asked) {
            self.session.say(note);
        }
    }

    fn say_continuing(&mut self, job: &JobView, saved: u64, lost: bool) {
        let words = downloading(job, self.dest, Some((saved, lost)));
        self.session.say(ui::sentence_start(&words));
    }
}

/// Why nothing can be done with what the last run left, if the folder that it
/// is in is not there now.
pub(crate) async fn still_away(
    session: &Session<'_>,
    jobs: &[JobView],
    dest: &Dest,
    record: &Record,
) -> Answer<Option<Stop>> {
    let folder = dest.folder();
    // The core waits for what it can go on with, and not for finished files.
    let is_away = session.is_away(jobs).await?
        || failure::has_lost_file(jobs) && folder.is_dir() && record.has_lost_disk(folder);
    Ok(match is_away {
        true => Some(failure::still_away(jobs, folder, record.database())),
        false => failure::finished_away(jobs, folder),
    })
}

/// What to say when a download begins. `saved`: what the last run left of it,
/// and whether that is known to be lost. The core doesn't say whether the
/// engine used the saved part, so if it isn't, this says only what is known.
pub(crate) fn downloading(job: &JobView, dest: &Dest, saved: Option<(u64, bool)>) -> String {
    let path = dest.shown(core_path(job)).display();
    let total = size_of(job, Size::of(job));
    match saved {
        None => format!("downloading {path} ({total})"),
        Some((saved, false)) => {
            let saved = ui::bytes(saved);
            format!("downloading {path} ({total}; {saved} saved by the last run)")
        }
        Some((saved, true)) => {
            let saved = ui::bytes(saved);
            format!("the saved part of {path} ({saved}) can't be used any more; starting over.")
        }
    }
}

/// `size`, and how many files that is if it is a torrent of several.
fn size_of(job: &JobView, size: Size) -> String {
    match &job.details.torrent {
        Some(torrent) => torrent::amount(torrent, size),
        None => size.to_string(),
    }
}

/// What to say when the format that the user `asked` for is a picture alone.
/// It can be what was wanted, and as easily a number out of the list of
/// `amd info` whose note was overlooked.
pub(crate) fn no_sound(job: &JobView, asked: Option<&str>) -> Option<String> {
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
pub(crate) fn started_over(saved: u64, p: &JobProgress) -> Option<bool> {
    if p.downloaded >= saved {
        Some(false)
    } else if p.downloaded > 0 || p.connections > 0 {
        Some(true)
    } else {
        None
    }
}

/// The core finished this job, and its file is still where it put it. That of
/// a torrent can be a folder.
pub(crate) fn is_finished(job: &JobView) -> bool {
    let is_torrent = job.details.torrent.is_some();
    let is_there = |dest: &PathBuf| dest.is_file() || is_torrent && dest.is_dir();
    job.state == JobState::Completed && job.dest.as_ref().is_some_and(is_there)
}

/// Whether it is a torrent that knows its files, and may have made them.
fn has_files(job: &JobView) -> bool {
    job.details.torrent.is_some() && job.dest.is_some()
}

pub(crate) fn of_total(job: &JobView) -> String {
    ui::of_total(failure::saved(job), Size::of(job))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{fs, time::Duration};

    use allmedia_core::{Core, LiveSources, PublicKey};
    use allmedia_testkit::{ServerConfig, serve};

    use super::*;
    use crate::info;

    /// The whole difference between `amd` now and with a key and an address
    /// built in. Here for both commands, which share a folder.
    #[tokio::test(flavor = "multi_thread")]
    async fn live_fixes_are_fetched_as_soon_as_there_is_a_key() {
        const FILES: [&str; 2] = ["/patches.signed", "/scripts.signed"];
        // The public key of the first test in RFC 8032: nobody's.
        let key: PublicKey = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        let server = serve(ServerConfig::new(1)).await;
        let sources = || LiveSources {
            patches: Some(server.url_for(FILES[0])),
            scripts: Some(server.url_for(FILES[1])),
        };
        let asked = || FILES.map(|file| server.state.requests_to(file).len());
        // Shared with the rest of the commands, not of this download only.
        let folder = paths::data().join("live-fixes");
        let get = || {
            let command = Command {
                source: Source::Link(server.url()),
                args: GetArgs::default(),
                dest: Dest::new(&GetArgs::default(), &paths::data()).unwrap(),
                record: Record::new("live-fixes").unwrap(),
                torrent_ip: None,
            };
            command.config()
        };
        for (n, config) in (1..).zip([&get as &(dyn Fn() -> CoreConfig + Sync), &info::config]) {
            let _ = fs::remove_dir_all(&folder);
            let without_a_key = [
                config(),
                LiveFixes::with_stand_in(Vec::new(), sources(), config),
            ];
            for config in without_a_key {
                let core = Core::spawn(config).await.unwrap();
                core.inspect(server.url().as_str()).await.unwrap();
                core.shutdown().await.unwrap();
                assert_eq!(asked(), [n - 1; 2], "there is no key");
                assert!(!folder.exists());
            }
            let config = LiveFixes::with_stand_in(vec![key], sources(), config);
            assert_eq!(config.live_fixes.as_ref().unwrap().folder, folder);
            let core = Core::spawn(config).await.unwrap();
            while core.live_fixes().looked_at.is_none() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            core.shutdown().await.unwrap();
            assert_eq!(asked(), [n; 2]);
        }
    }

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
                ranges: None,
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
