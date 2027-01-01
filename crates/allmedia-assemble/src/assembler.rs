//! Starting an assembly, watching it, and its way from parts to one file.

use std::{
    collections::{HashMap, VecDeque},
    ffi::OsStr,
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use allmedia_engine::Engine;
use allmedia_media::{
    Container, MediaError, MediaOp, MediaRouter, Output, Progress as Done, StreamDesc, Unsupported,
};
use allmedia_net::Net;
use allmedia_stream::{Connections, StreamRequest};
use tokio::task::{JoinHandle, JoinSet};
use tracing::warn;

use crate::{
    AssembleError, Assembly, DashStream, HlsStream, Part, PartError, PartId, PartRole, Progress,
    ResumeRecord,
    download::Run,
    folder::{self, Note, WorkFolder, blocking},
    hold, packed, pieces,
    plan::{self, Ready, Way},
    record::{PartRecord, Saved, on_disk},
    room::Space,
    shared::Shared,
    start::{self, Delay},
    timeline::{self, Refused},
};

/// Starts assemblies. Cheap to clone; clones share the engine, the client
/// and the media backends.
#[derive(Clone)]
pub struct Assembler {
    pub(crate) engine: Engine,
    net: Net,
    router: Arc<MediaRouter>,
}

impl Assembler {
    /// An assembler that downloads files with `engine`, streams with `net`,
    /// and has the parts put together by the backends of `router`.
    ///
    /// Give it the client the engine has, so that all downloads together
    /// keep to the connections a host allows. The engine's global speed
    /// limit holds for the streams too.
    pub fn new(engine: Engine, net: Net, router: Arc<MediaRouter>) -> Self {
        Self {
            engine,
            net,
            router,
        }
    }

    /// An HLS stream that is fetched with this assembler's client. Give the
    /// request an identity; see [`HlsStream`].
    pub fn hls(&self, request: StreamRequest) -> HlsStream {
        HlsStream::new(self.net.clone(), request)
    }

    /// A DASH stream whose manifest and pieces are fetched with this
    /// assembler's client. Give the request an identity; see
    /// [`DashStream`].
    pub fn dash(&self, request: StreamRequest) -> DashStream {
        DashStream::new(self.net.clone(), request)
    }

    /// Whether the media backends can do everything the assembly needs.
    ///
    /// Asks from what the parts say they hold. It touches no file and sends
    /// no request, so it can be asked while the user is still choosing.
    /// [`start`](Self::start) asks again before it does anything.
    ///
    /// # Errors
    ///
    /// The first operation that no backend takes, with each one's reason.
    pub fn check(&self, assembly: &Assembly) -> Result<(), Unsupported> {
        plan::beforehand(&self.router, assembly).map(drop)
    }

    /// Whether the media backends could still put the parts together if part
    /// `part` held `holds`, whatever it says itself.
    ///
    /// For an assembly that has failed because another backend found that in
    /// the part ([`MediaError::InputUnfit`]): it tells whether these ones
    /// would have been of use. They haven't looked at the part, so it can be
    /// that they would not take it either. No file is touched for the answer.
    pub fn could_use(&self, assembly: &Assembly, part: usize, holds: &[StreamDesc]) -> bool {
        plan::has_way_for(&self.router, assembly, part, holds)
    }

    /// Starts the assembly in the background. Needs a tokio runtime.
    ///
    /// `resume` is the record of an earlier run of this assembly, made in
    /// the same work folder. The links of the parts may be others by now,
    /// and so may the destination. Without a record, or with one that is
    /// about other parts or another version of this crate, the work folder
    /// is emptied and everything is downloaded anew. The exception is a folder
    /// that a run of the same parts left behind before its record was stored,
    /// because the app was killed: without a record, the pieces of its streams
    /// are used. [`recover`](crate::recover) tells how much that is.
    pub fn start(&self, assembly: Assembly, resume: Option<ResumeRecord>) -> AssemblyHandle {
        let shapes: Vec<String> = assembly.parts.iter().map(Part::shape).collect();
        let is_none = resume.is_none();
        let resumed = resume.and_then(|record| record.into_parts(&shapes));
        let begins = match (&resumed, is_none) {
            (Some(_), _) => Begin::Record,
            (None, true) => Begin::Folder,
            (None, false) => Begin::Zero,
        };
        let untouched = |shape| PartRecord {
            shape,
            saved: Saved::Nothing,
        };
        let records =
            resumed.unwrap_or_else(|| shapes.into_iter().map(untouched).collect::<Vec<_>>());
        let streams = assembly.parts.iter().map(Part::is_stream);
        let shared = Arc::new(Shared::new(records.into_iter().zip(streams).collect()));
        let task = tokio::spawn(run(self.clone(), assembly, begins, Arc::clone(&shared)));
        AssemblyHandle {
            control: AssemblyControl { shared },
            task: Some(task),
        }
    }
}

/// Shows the backends by name.
impl fmt::Debug for Assembler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Assembler")
            .field("router", &self.router)
            .finish_non_exhaustive()
    }
}

/// How an assembly ended, when it didn't fail.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The file is at its place, and the work folder is gone, unless
    /// [`AssemblyOptions::keep_note`](crate::AssemblyOptions::keep_note) is
    /// set.
    Completed {
        /// The finished file.
        path: PathBuf,
        /// Its size.
        bytes: u64,
    },
    /// Stopped by a pause. Everything has stopped, and the record says how
    /// far it is.
    Paused(ResumeRecord),
}

/// A running assembly.
///
/// Dropping the handle stops the assembly, as a pause does, but without
/// anyone waiting for it: it still writes out what it holds, which takes a
/// moment. A start in the same work folder waits for that.
#[derive(Debug)]
#[must_use = "dropping the handle stops the assembly"]
pub struct AssemblyHandle {
    control: AssemblyControl,
    /// `None` once it has ended.
    task: Option<JoinHandle<Result<Outcome, AssembleError>>>,
}

impl AssemblyHandle {
    /// A remote for this assembly that can be cloned and kept while another
    /// task waits in [`AssemblyHandle::wait`]. Dropping it stops nothing.
    pub fn control(&self) -> AssemblyControl {
        self.control.clone()
    }

    /// See [`AssemblyControl::progress`].
    pub fn progress(&self) -> Progress {
        self.control.progress()
    }

    /// See [`AssemblyControl::pause`].
    pub fn pause(&self) {
        self.control.pause();
    }

    /// See [`AssemblyControl::cancel`].
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// See [`AssemblyControl::resume_record`].
    pub fn resume_record(&self) -> ResumeRecord {
        self.control.resume_record()
    }

    /// Whether it has ended, one way or another.
    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Waits until the assembly is finished, paused or has failed. By then
    /// every part has stopped. To remove the work folder after that, use
    /// [`discard`](crate::discard): it copes with a file that a stopped
    /// stream still creates in the next moment.
    ///
    /// A pause is answered at once, but for the last sync of a file that has
    /// just arrived whole: that is waited for.
    ///
    /// After an error, a [`control`](Self::control) that was kept has the
    /// record to carry on from. A future that is dropped before it is ready
    /// stops the assembly, like the handle.
    pub async fn wait(mut self) -> Result<Outcome, AssembleError> {
        let Some(task) = &mut self.task else {
            return Ok(Outcome::Paused(self.control.resume_record()));
        };
        let ended = task.await;
        self.task = None;
        ended.map_err(AssembleError::Crashed)?
    }
}

impl Drop for AssemblyHandle {
    fn drop(&mut self) {
        if self.task.is_some() {
            self.control.pause();
        }
    }
}

/// Progress and pause for a running assembly, without owning it.
#[derive(Debug, Clone)]
pub struct AssemblyControl {
    shared: Arc<Shared>,
}

impl AssemblyControl {
    /// How far the assembly is, as one download.
    pub fn progress(&self) -> Progress {
        self.shared.progress()
    }

    /// What to start again with. Ask for it now and then while the assembly
    /// runs and store it, so a crash loses a few seconds at the most; and
    /// after an error, to carry on when its reason is gone.
    pub fn resume_record(&self) -> ResumeRecord {
        self.shared.record()
    }

    /// The assembly was told to stop, and only a slow disk keeps it from
    /// ending. [`resume_record`](Self::resume_record) has everything that was
    /// written by now, so a program that has to quit can do so.
    pub fn awaits_disk(&self) -> bool {
        self.shared.awaits_disk()
    }

    /// Stops every part, or the media operation when the parts are complete.
    /// The assembly then ends with [`Outcome::Paused`].
    pub fn pause(&self) {
        self.shared.pause();
    }

    /// The same for an assembly that is given up: nothing of it has to be
    /// kept. It doesn't wait for a slow disk to take what was received, and
    /// also ends that wait for one that was paused. What is in the work folder
    /// is of no use then, whatever the record says: remove it with
    /// [`discard`](crate::discard) once the assembly has ended.
    ///
    /// If the file was just getting its place, the assembly ends with
    /// [`Outcome::Completed`] all the same.
    pub fn cancel(&self) {
        self.shared.drop_all();
    }
}

/// What a run begins with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Begin {
    /// What the record says, as far as the folder bears it out.
    Record,
    /// What the folder has, if it is of the same parts.
    Folder,
    Zero,
}

async fn run(
    assembler: Assembler,
    assembly: Assembly,
    begins: Begin,
    shared: Arc<Shared>,
) -> Result<Outcome, AssembleError> {
    if let Some(why) = assembly.fault() {
        return Err(AssembleError::Invalid(why));
    }
    assembler.check(&assembly)?;
    let paused = || Ok(Outcome::Paused(shared.record()));

    let claimed = WorkFolder::claim_unless(&assembly.work, shared.paused()).await?;
    let Some(folder) = claimed else {
        return paused();
    };
    if shared.is_paused() {
        // It was made just now, if there is nothing in it.
        let _ = blocking(move || folder.remove_if_empty()).await;
        return paused();
    }
    let shapes: Vec<String> = assembly.parts.iter().map(Part::shape).collect();
    let connections = assembly.options.connections.map(Connections::new);
    let roles = (assembly.parts.iter().enumerate()).map(|(index, part)| PartId::of(index, part));
    let run = Arc::new(Run {
        engine: assembler.engine,
        options: assembly.options.clone(),
        folder,
        roles: roles.map(|part| part.role).collect(),
        connections,
        space: Space::new(&assembly, Arc::clone(&shared)),
        shared: Arc::clone(&shared),
    });

    // Before anything is downloaded: is there a file already, and is it
    // this assembly's own?
    let (note, placed) = files(&assembly.work, {
        let run = Arc::clone(&run);
        let (work, dest) = (assembly.work.clone(), assembly.dest.clone());
        let overwrite = assembly.options.overwrite;
        let shapes = shapes.clone();
        move || {
            let note = Note::read(&work);
            // Without a record everything is made anew, but not beside a
            // result that is there. The record may not have been stored.
            let ours = note
                .as_ref()
                .filter(|note| begins == Begin::Record || !overwrite && note.is_of(&shapes));
            let placed = ours.and_then(|note| note.placed(&dest));
            if placed.is_none() && !overwrite && folder::exists(&dest) {
                run.folder.remove_if_empty()?;
                return Err(AssembleError::DestinationExists { path: dest });
            }
            Ok((note, placed))
        }
    })
    .await?;
    if let Some((path, bytes)) = placed {
        // An earlier run was cut off after its last step but one.
        return Ok(complete(run, path, bytes).await);
    }

    let streams: Vec<bool> = assembly.parts.iter().map(Part::is_stream).collect();
    files(&assembly.work, {
        let (run, work) = (Arc::clone(&run), assembly.work.clone());
        move || {
            if let Some(mut note) = note {
                note.withdraw(&work)?;
            }
            let is_there = match begins {
                Begin::Record => true,
                Begin::Folder => folder::shapes(&work).as_ref() == Some(&shapes),
                Begin::Zero => false,
            };
            if !is_there {
                run.folder.clear()?;
                return run.folder.note_shapes(&shapes);
            }
            run.folder.note_shapes(&shapes)?;
            for (index, is_stream) in streams.into_iter().enumerate() {
                let saved = on_disk(&work, index, is_stream, run.shared.saved(index));
                run.shared.stand(index, saved);
            }
            Ok(())
        }
    })
    .await?;

    let downloaded = download(&run, &assembly.parts).await;
    // A part that is not complete and has not failed was stopped.
    if downloaded.is_err() || shared.is_paused() || !shared.incomplete().is_empty() {
        if shared.record().downloaded() == 0 {
            leave_nothing(&run, assembly.parts.len()).await;
        }
        return downloaded.and_then(|()| paused());
    }

    let finished = finish(&run, &assembler.router, &assembly).await;
    if finished.is_err() {
        // Something may be wrong with the parts. A record that is handed in
        // still counts.
        let _ = blocking(move || run.folder.forget_shapes()).await;
        return finished.and_then(|_| paused());
    }
    let Some((path, bytes)) = finished? else {
        return paused();
    };
    Ok(complete(run, path, bytes).await)
}

/// Removes the work folder of a run that has got nothing. What can't be
/// removed is empty, and goes with the next run.
async fn leave_nothing(run: &Arc<Run>, parts: usize) {
    for index in 0..parts {
        run.shared.stand(index, Saved::Nothing);
    }
    let run = Arc::clone(run);
    let _ = blocking(move || run.folder.remove()).await;
}

/// Runs file work where it may block. `about` is named when it panics.
async fn files<T: Send + 'static>(
    about: &Path,
    work: impl FnOnce() -> Result<T, AssembleError> + Send + 'static,
) -> Result<T, AssembleError> {
    blocking(work)
        .await
        .map_err(|error| AssembleError::io(about, error))?
}

/// The end of an assembly whose file is at its place. The work folder goes,
/// or is emptied but for the note. If some of it can't be removed, the
/// download is a success all the same.
async fn complete(run: Arc<Run>, path: PathBuf, bytes: u64) -> Outcome {
    let _ = blocking(move || {
        if run.options.keep_note {
            run.folder.clear_but_the_note()
        } else {
            run.folder.remove()
        }
    })
    .await;
    Outcome::Completed { path, bytes }
}

/// Downloads every part that is not complete, all at the same time. The
/// first that fails stops the others.
async fn download(run: &Arc<Run>, parts: &[Part]) -> Result<(), AssembleError> {
    let mut running = JoinSet::new();
    // Which part a task is for: one that panics can't tell.
    let mut ids = HashMap::new();
    let missing = run.shared.incomplete();
    let streams = missing.iter().copied();
    run.space
        .expect(streams.filter(|index| parts[*index].is_stream()));
    for index in missing {
        let part = parts[index].clone();
        let id = PartId::of(index, &part);
        let run = Arc::clone(run);
        let task = running.spawn(async move {
            match part {
                Part::File { source, .. } => run.file(index, source).await,
                Part::Stream { stream, .. } => {
                    let ended = run.stream(index, stream).await;
                    run.space.heard(index);
                    ended
                }
            }
        });
        ids.insert(task.id(), id);
    }
    let mut failed = None;
    while let Some(ended) = running.join_next_with_id().await {
        let (task, cause) = match ended {
            Ok((_, Ok(()))) => continue,
            Ok((task, Err(cause))) => (task, cause),
            Err(crash) => (crash.id(), PartError::Crashed(crash)),
        };
        run.shared.halt();
        let part = ids[&task];
        // One that crashed did not say that it stands still.
        run.shared.stand_here(part.index);
        // What fails after the first was told to stop by then.
        failed.get_or_insert(AssembleError::Part {
            part,
            cause: Box::new(cause),
        });
    }
    failed.map_or(Ok(()), Err)
}

/// Puts the complete parts together and gives the result its name. Returns
/// that and its size, or `None` when it was paused; the parts are there still.
async fn finish(
    run: &Arc<Run>,
    router: &MediaRouter,
    assembly: &Assembly,
) -> Result<Option<(PathBuf, u64)>, AssembleError> {
    run.shared.finishing(Some(0.0));
    let work = assembly.work.clone();
    let shapes = assembly.parts.iter().map(Part::shape).collect();
    let mut note = Note::new(&work, &assembly.dest, shapes);

    // The note first: whatever is written beside the destination from here
    // on is found again after a crash.
    let prepared = files(&work, {
        let (run, note, work) = (Arc::clone(run), note.clone(), work.clone());
        let parts = assembly.parts.clone();
        let (guessed, is_alone) = (plan::is_guessed(assembly), assembly.parts.len() == 1);
        move || {
            if let Some(home) = note.temporary().parent() {
                std::fs::create_dir_all(home).map_err(|error| AssembleError::io(home, error))?;
            }
            note.write(&work)?;
            let (mut all, mut starts, mut change) = (Vec::new(), Vec::new(), None);
            for (index, part) in parts.into_iter().enumerate() {
                let id = PartId::of(index, &part);
                let mut part = ready(&run.folder, index, part)?;
                packed::as_found(&mut part, guessed);
                let told = packed::join(&mut part, id, is_alone, run.folder.raw(index))?;
                all.push(part);
                starts.push(told.start);
                change = change.or(told.change);
            }
            let delays = start::delays(&all, &starts);
            Ok((all, delays, change))
        }
    })
    .await;
    let (ready, delays, change) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            remove_made(run, assembly.parts.len()).await;
            return Err(error);
        }
    };

    let is_timed = |part: &Ready| {
        part.pieces()
            .is_some_and(|pieces| !pieces.periods.is_empty())
    };
    let ended = if ready.iter().any(is_timed) {
        match lay_out(run, assembly, ready).await {
            Ok((ready, done)) => {
                let started = (done, delays.as_slice());
                put_together(run, router, assembly, ready, note.temporary(), started).await
            }
            Err(error) => Err(error),
        }
    } else {
        let started = (0.0, delays.as_slice());
        put_together(run, router, assembly, ready, note.temporary(), started).await
    };
    let ended = ended.map_err(|error| match (change, error) {
        // The backends that are there have no better word for it.
        (Some(change), AssembleError::Finish { cause, .. }) if is_about_media(&cause) => {
            // It is the only part, whatever it was taken for.
            let (index, role) = (0, PartRole::Sound);
            let part = PartId { index, role };
            AssembleError::Changes { part, change }
        }
        (_, error) => error,
    });

    let written = files(&work, {
        let (run, work) = (Arc::clone(run), work.clone());
        let (named, overwrite) = (assembly.dest.clone(), assembly.options.overwrite);
        let (count, asked) = (assembly.parts.len(), assembly.finish.container());
        move || {
            let placed = ended.and_then(|made| {
                let dest = named_after(named.clone(), asked, made);
                let bytes = folder::size_of(note.temporary()).ok_or_else(|| {
                    let none = std::io::ErrorKind::NotFound.into();
                    AssembleError::io(note.temporary(), none)
                })?;
                note.finished(bytes, &dest);
                note.write(&work)?;
                // Leave to replace a file is for the one that was named.
                folder::place(note.temporary(), &dest, overwrite && dest == named)?;
                Ok((dest, bytes))
            });
            if placed.is_err() {
                // The parts stay. What was made of them is made again. If the
                // note can't be put right, it is at the next start; why this
                // one ended says more.
                let _ = note.withdraw(&work);
                run.folder.remove_made(count);
            }
            placed
        }
    })
    .await;
    match written {
        Ok(placed) => {
            run.shared.finishing(Some(1.0));
            Ok(Some(placed))
        }
        Err(AssembleError::Finish { cause, .. })
            if cause.is_cancelled() && run.shared.is_paused() =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Removes what was made of the parts on the way to the result.
async fn remove_made(run: &Arc<Run>, parts: usize) {
    let run = Arc::clone(run);
    let _ = blocking(move || run.folder.remove_made(parts)).await;
}

/// Whether an operation failed for what is in a part, and not for the disk.
fn is_about_media(error: &MediaError) -> bool {
    matches!(
        error,
        MediaError::InputUnfit { .. } | MediaError::InputUnreadable { .. }
    )
}

/// The share of a finish that laying out takes: about as many bytes are
/// written as by the operation after it.
const LAID_OUT: f32 = 0.5;

/// Puts the tracks of a DASH stream on the clock they share; see
/// [`timeline`]. Returns them with the share of the finish that is behind.
async fn lay_out(
    run: &Arc<Run>,
    assembly: &Assembly,
    parts: Vec<Ready>,
) -> Result<(Vec<Ready>, f32), AssembleError> {
    let ids: Vec<PartId> = (assembly.parts.iter().enumerate())
        .map(|(index, part)| PartId::of(index, part))
        .collect();
    let run = Arc::clone(run);
    let paths: Vec<PathBuf> = (0..ids.len())
        .map(|index| run.folder.stream(index))
        .collect();
    files(&assembly.work, move || {
        let mut behind = 0.0;
        let laid = timeline::lay_out(parts, |done| {
            behind = done * LAID_OUT;
            run.shared.finishing(Some(behind));
            !run.shared.is_paused()
        });
        laid.map(|parts| (parts, behind))
            .map_err(|refused| match refused {
                Refused::OutOfStep(index) => AssembleError::OutOfStep { part: ids[index] },
                Refused::Stopped => AssembleError::Finish {
                    part: None,
                    cause: Box::new(MediaError::Cancelled),
                },
                Refused::Io(index, error) => AssembleError::Finish {
                    part: Some(ids[index]),
                    cause: Box::new(MediaError::input(&paths[index], &error)),
                },
            })
    })
    .await
}

/// The destination of a result that was to be in `asked` and is in `made`.
fn named_after(dest: PathBuf, asked: Container, made: Container) -> PathBuf {
    let is_asked = |ext: &OsStr| ext.eq_ignore_ascii_case(asked.extension());
    if made != asked && dest.extension().is_some_and(is_asked) {
        dest.with_extension(made.extension())
    } else {
        dest
    }
}

/// The share of the finish that is behind, and the files that have to start
/// later than a backend makes them.
type Started<'a> = (f32, &'a [Delay]);

/// Has the backends make `out` of the parts. Returns the container it is in.
///
/// What the parts hold was said by a site, or guessed, before a byte of them
/// was here. A backend that finds something else says what, and then the
/// operations are planned again with that, for another container where the
/// first can't hold it. A backend that can't work with a part as it is makes
/// room for the others. So does one that calls a part damaged, as some are
/// stricter than others: the part is damaged when the last backend says so.
async fn put_together(
    run: &Run,
    router: &MediaRouter,
    assembly: &Assembly,
    mut parts: Vec<Ready>,
    out: &Path,
    started: Started<'_>,
) -> Result<Container, AssembleError> {
    let guessed = plan::is_guessed(assembly);
    let failed = |parts: &[Ready], cause: Box<MediaError>| {
        let index = about(parts, &cause);
        AssembleError::Finish {
            part: index.map(|index| PartId::of(index, &assembly.parts[index])),
            cause,
        }
    };
    let mut all = plan::containers_for(assembly, &parts);
    let container = all[0];
    // As long as the parts are what they were to be, so is the result.
    let mut containers = all[..1].to_vec();

    let mut left = router.clone();
    let mut way = Way {
        ops: plan::afterwards(&left, &parts, out, container)?,
        container,
        nameless: Vec::new(),
    };
    let mut more = VecDeque::new();
    let mut tried = vec![parts.clone()];
    let mut first = None;
    loop {
        let (by, error) = match operate(run, &left, &way.ops, started).await {
            Ok(made) if way.is_kept_in(&made) => return Ok(way.container),
            Ok(_) => {
                // Better no file than one without its sound.
                let Some(next) = more.pop_front() else {
                    let why = first.unwrap_or_else(|| {
                        let reason = "a stream of it can't be copied";
                        Box::new(MediaError::unfit(out, reason, Vec::new()))
                    });
                    return Err(failed(&parts, why));
                };
                way = next;
                continue;
            }
            Err(failure) => failure,
        };
        let damaged = match *error {
            MediaError::InputUnfit { .. } => false,
            MediaError::InputUnreadable { .. } => true,
            _ => return Err(failed(&parts, error)),
        };
        let right = put_right(&parts, &error, guessed).filter(|right| !tried.contains(right));
        // The first that is not about damage says most: it is about the parts
        // as they were to be.
        let why = if damaged {
            error
        } else {
            first.take().unwrap_or(error)
        };

        if let Some(right) = right {
            tried.push(right.clone());
            all = plan::containers_for(assembly, &right);
            let mut ways = plan::ways(&left, &right, out, &all);
            if let Some(best) = ways.pop_front() {
                (parts, containers) = (right, all.clone());
                (way, more, first) = (best, ways, Some(why));
                continue;
            }
        }
        let others = by.and_then(|by| without(&left, by));
        let again = others.and_then(|others| {
            let mut ways = plan::ways(&others, &parts, out, &containers);
            Some((others, ways.pop_front()?, ways))
        });
        let Some(again) = again else {
            return Err(failed(&parts, why));
        };
        (left, way, more) = again;
        if !damaged {
            first = Some(why);
        }
    }
}

/// Which part the error is about, if it names a file of one.
fn about(parts: &[Ready], error: &MediaError) -> Option<usize> {
    let path = error.path()?;
    parts.iter().position(|part| part.has(path))
}

/// The parts with what `error` says one of them holds. `None` if that is
/// nothing new.
fn put_right(parts: &[Ready], error: &MediaError, guessed: bool) -> Option<Vec<Ready>> {
    let MediaError::InputUnfit { holds, .. } = error else {
        return None;
    };
    let index = about(parts, error)?;
    let mut parts = parts.to_vec();
    parts[index] = plan::corrected(&parts[index], holds, guessed)?;
    Some(parts)
}

/// The router without this backend. `None` when that is not for this crate to
/// decide: the user limited the router to one.
fn without(router: &MediaRouter, backend: &str) -> Option<MediaRouter> {
    if router.backend_override().is_some() {
        return None;
    }
    let others = router.names().into_iter().filter(|name| *name != backend);
    let others = others.filter_map(|name| router.backend(name).cloned());
    Some(MediaRouter::new(others.collect()))
}

/// A complete part for the finish. Blocks.
fn ready(folder: &WorkFolder, index: usize, part: Part) -> Result<Ready, AssembleError> {
    Ok(match part {
        Part::File { input, .. } => Ready::File {
            path: folder.file(index),
            input,
        },
        Part::Stream { input, .. } => {
            let path = folder.stream(index);
            Ready::Stream {
                pieces: pieces::load(&path).ok_or_else(|| {
                    let gone = std::io::Error::other("pieces of the stream are gone");
                    AssembleError::io(&path, gone)
                })?,
                joined: folder.joined(index),
                input,
            }
        }
    })
}

/// Carries the operations out, one after the other, as what is left of the
/// finish. A file that has to start later is made to do so. Returns the streams that
/// the last of them wrote. An error comes with the name of the backend that
/// had it.
async fn operate(
    run: &Run,
    router: &MediaRouter,
    ops: &[MediaOp],
    (done, delays): Started<'_>,
) -> Result<Vec<StreamDesc>, (Option<&'static str>, Box<MediaError>)> {
    let count = ops.len() as f32;
    let overall = |share: f32| Some(done + (1.0 - done) * share);
    let mut made = Vec::new();
    for (before, op) in ops.iter().enumerate() {
        let before = before as f32;
        let sink = |progress: Done| {
            run.shared.finishing(match progress {
                Done::Fraction(share) => overall((before + share) / count),
                // How much there is to write is not known.
                Done::Bytes(_) => None,
            });
        };
        let by = router.plan(&op.spec()).ok().map(|backend| backend.name());
        let output = router
            .run(op.clone(), &sink, run.shared.cancel_token())
            .await
            .map_err(|error| (by, Box::new(error)))?;
        made = output.streams;
        hold_back(op.out(), delays)
            .await
            .map_err(|error| (by, Box::new(error)))?;
        run.shared.finishing(overall((before + 1.0) / count));
    }
    Ok(made)
}

/// Holds back the file that an operation wrote, if it is one that has to start
/// later. The merge keeps to that.
async fn hold_back(out: &Output, delays: &[Delay]) -> Result<(), MediaError> {
    let Some(delay) = delays.iter().find(|delay| delay.path == out.path).cloned() else {
        return Ok(());
    };
    let seconds = start::seconds(delay.ticks);
    if !matches!(out.container, Container::Mp4 | Container::M4a) {
        warn!(
            "a part starts {seconds:.3} s too early, as {} has no delay",
            out.container
        );
        return Ok(());
    }
    let path = delay.path.clone();
    let held = blocking(move || hold::hold_back(&delay.path, delay.ticks)).await;
    held.flatten().map_err(|error| MediaError::io(path, error))
}
