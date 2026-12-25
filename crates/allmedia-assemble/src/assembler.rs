//! Starting an assembly, watching it, and its way from parts to one file.

use std::{collections::HashMap, fmt, future::Future, path::PathBuf, sync::Arc};

use allmedia_engine::Engine;
use allmedia_media::{
    Container, MediaError, MediaOp, MediaRouter, Progress as Done, StreamKind, Unsupported,
};
use allmedia_net::Net;
use allmedia_stream::StreamRequest;
use tokio::task::{JoinHandle, JoinSet};

use crate::{
    AssembleError, Assembly, HlsStream, Part, PartError, PartId, Progress, ResumeRecord,
    download::Run,
    folder::{self, Note, WorkFolder, blocking},
    pieces,
    plan::{self, Ready},
    record::{PartRecord, Saved},
    shared::Shared,
};

/// Starts assemblies. Cheap to clone; clones share the engine, the client
/// and the media backends.
#[derive(Clone)]
pub struct Assembler {
    engine: Engine,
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

    /// Starts the assembly in the background. Needs a tokio runtime.
    ///
    /// `resume` is the record of an earlier run of this assembly, made in
    /// the same work folder. The links of the parts may be others by now,
    /// and so may the destination. Without a record, or with one that is
    /// about other parts or another version of this crate, the work folder
    /// is emptied and everything is downloaded anew.
    pub fn start(&self, assembly: Assembly, resume: Option<ResumeRecord>) -> AssemblyHandle {
        let shapes: Vec<String> = assembly.parts.iter().map(Part::shape).collect();
        let resumed = resume.and_then(|record| record.into_parts(&shapes));
        let carries_on = resumed.is_some();
        let untouched = |shape| PartRecord {
            shape,
            saved: Saved::Nothing,
        };
        let records =
            resumed.unwrap_or_else(|| shapes.into_iter().map(untouched).collect::<Vec<_>>());
        let streams = assembly.parts.iter().map(Part::is_stream);
        let shared = Arc::new(Shared::new(records.into_iter().zip(streams).collect()));
        let task = tokio::spawn(run(self.clone(), assembly, carries_on, Arc::clone(&shared)));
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
    /// The file is at its place, and the work folder is gone.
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

    /// Stops every part, or the media operation when the parts are complete.
    /// The assembly then ends with [`Outcome::Paused`].
    pub fn pause(&self) {
        self.shared.pause();
    }
}

/// Runs `work`, unless a pause comes first. Only for work that may be
/// dropped at any moment.
async fn unless_paused<T>(shared: &Shared, work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = shared.paused() => None,
        done = work => Some(done),
    }
}

async fn run(
    assembler: Assembler,
    assembly: Assembly,
    carries_on: bool,
    shared: Arc<Shared>,
) -> Result<Outcome, AssembleError> {
    if let Some(why) = assembly.fault() {
        return Err(AssembleError::Invalid(why));
    }
    assembler.check(&assembly)?;
    let paused = || Ok(Outcome::Paused(shared.record()));

    let claimed = unless_paused(&shared, WorkFolder::claim(&assembly.work)).await;
    let Some(folder) = claimed.transpose()? else {
        return paused();
    };
    let run = Arc::new(Run {
        engine: assembler.engine,
        options: assembly.options.clone(),
        folder,
        shared: Arc::clone(&shared),
    });

    // Before anything is downloaded: is there a file already, and is it
    // this assembly's own?
    let (note, placed) = files(&assembly.work, {
        let run = Arc::clone(&run);
        let (work, dest) = (assembly.work.clone(), assembly.dest.clone());
        let overwrite = assembly.options.overwrite;
        move || {
            let note = Note::read(&work);
            let ours = note.as_ref().filter(|_| carries_on);
            let placed = ours.and_then(|note| note.placed(&dest));
            if placed.is_none() && !overwrite && folder::exists(&dest) {
                run.folder.remove_if_empty()?;
                return Err(AssembleError::DestinationExists { path: dest });
            }
            Ok((note, placed))
        }
    })
    .await?;
    if let Some(bytes) = placed {
        // An earlier run was cut off after its last step but one.
        return Ok(complete(run, assembly.dest, bytes).await);
    }

    let streams: Vec<bool> = assembly.parts.iter().map(Part::is_stream).collect();
    files(&assembly.work, {
        let (run, work) = (Arc::clone(&run), assembly.work.clone());
        move || {
            if let Some(mut note) = note {
                note.withdraw(&work)?;
            }
            if !carries_on {
                return run.folder.clear();
            }
            for (index, is_stream) in streams.into_iter().enumerate() {
                let saved = on_disk(&run.folder, index, is_stream, run.shared.saved(index));
                run.shared.stand(index, saved);
            }
            Ok(())
        }
    })
    .await?;

    download(&run, &assembly.parts).await?;
    // A part that is not complete and has not failed was stopped.
    if shared.is_paused() || !shared.incomplete().is_empty() {
        return paused();
    }

    let Some(bytes) = finish(&run, &assembler.router, &assembly).await? else {
        return paused();
    };
    Ok(complete(run, assembly.dest, bytes).await)
}

/// Runs file work where it may block. `about` is named when it panics.
async fn files<T: Send + 'static>(
    about: &std::path::Path,
    work: impl FnOnce() -> Result<T, AssembleError> + Send + 'static,
) -> Result<T, AssembleError> {
    blocking(work)
        .await
        .map_err(|error| AssembleError::io(about, error))?
}

/// The end of an assembly whose file is at its place. The work folder goes.
/// If some of it can't be removed, the download is a success all the same.
async fn complete(run: Arc<Run>, path: PathBuf, bytes: u64) -> Outcome {
    let _ = blocking(move || run.folder.remove()).await;
    Outcome::Completed { path, bytes }
}

/// What the record says about a part, checked against the work folder.
/// Blocks.
fn on_disk(folder: &WorkFolder, index: usize, is_stream: bool, saved: Saved) -> Saved {
    if is_stream {
        return match saved {
            Saved::Complete { .. } | Saved::Stream(_) => {
                match (pieces::load(&folder.stream(index)), saved) {
                    // Also when the record is older than the last piece.
                    (Some(pieces), _) => Saved::Complete {
                        bytes: pieces.bytes,
                    },
                    (None, Saved::Complete { .. }) => Saved::Nothing,
                    (None, saved) => saved,
                }
            }
            _ => Saved::Nothing,
        };
    }
    let there = folder::size_of(&folder.file(index));
    match saved {
        Saved::Complete { bytes } if there != Some(bytes) => Saved::Nothing,
        // The engine gives a file this name only when all of it is there.
        // The record is older than that.
        Saved::File(state) if there == Some(state.total) => Saved::Complete { bytes: state.total },
        Saved::Stream(_) => Saved::Nothing,
        saved => saved,
    }
}

/// Downloads every part that is not complete, all at the same time. The
/// first that fails stops the others.
async fn download(run: &Arc<Run>, parts: &[Part]) -> Result<(), AssembleError> {
    let mut running = JoinSet::new();
    // Which part a task is for: one that panics can't tell.
    let mut ids = HashMap::new();
    for index in run.shared.incomplete() {
        let part = parts[index].clone();
        let id = PartId::of(index, &part);
        let run = Arc::clone(run);
        let task = running.spawn(async move {
            match part {
                Part::File { source, .. } => run.file(index, source).await,
                Part::Stream { stream, .. } => run.stream(index, stream).await,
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
/// its size, or `None` when it was paused; the parts are there still.
async fn finish(
    run: &Arc<Run>,
    router: &MediaRouter,
    assembly: &Assembly,
) -> Result<Option<u64>, AssembleError> {
    run.shared.finishing(Some(0.0));
    let work = assembly.work.clone();
    let mut note = Note::new(&work, &assembly.dest);

    // The note first: whatever is written beside the destination from here
    // on is found again after a crash.
    let ready = files(&work, {
        let (run, note, work) = (Arc::clone(run), note.clone(), work.clone());
        let parts = assembly.parts.clone();
        move || {
            if let Some(home) = note.temporary().parent() {
                std::fs::create_dir_all(home).map_err(|error| AssembleError::io(home, error))?;
            }
            note.write(&work)?;
            parts
                .into_iter()
                .enumerate()
                .map(|(index, part)| ready(&run.folder, index, part))
                .collect::<Result<Vec<_>, _>>()
        }
    })
    .await?;

    let container: Container = assembly.finish.container();
    let ops = plan::afterwards(router, &ready, note.temporary(), container)?;
    let mut ended = operate(run, router, ops).await;
    if assembly.options.guessed
        && let [part] = ready.as_slice()
    {
        for kind in [StreamKind::Video, StreamKind::Audio] {
            // The error to report is the one about the whole part.
            if !matches!(ended, Err(MediaError::InputUnfit { .. })) {
                break;
            }
            let less = plan::only(part, kind).and_then(|part| {
                plan::afterwards(router, &[part], note.temporary(), container).ok()
            });
            let Some(ops) = less else { continue };
            match operate(run, router, ops).await {
                Err(MediaError::InputUnfit { .. }) => {}
                other => ended = other,
            }
        }
    }

    let ended = ended.map_err(|cause| {
        let about = cause.path();
        let index = about.and_then(|path| ready.iter().position(|part| part.has(path)));
        AssembleError::Finish {
            part: index.map(|index| PartId::of(index, &assembly.parts[index])),
            cause: Box::new(cause),
        }
    });

    let written = files(&work, {
        let (run, work) = (Arc::clone(run), work.clone());
        let (dest, overwrite) = (assembly.dest.clone(), assembly.options.overwrite);
        let count = assembly.parts.len();
        move || {
            let placed = ended.and_then(|()| {
                let bytes = folder::size_of(note.temporary()).ok_or_else(|| {
                    let none = std::io::ErrorKind::NotFound.into();
                    AssembleError::io(note.temporary(), none)
                })?;
                note.finished(bytes);
                note.write(&work)?;
                folder::place(note.temporary(), &dest, overwrite)?;
                Ok(bytes)
            });
            if placed.is_err() {
                // The parts stay. What was made of them is made again. If the
                // note can't be put right, it is at the next start; why this
                // one ended says more.
                let _ = note.withdraw(&work);
                for index in 0..count {
                    let _ = std::fs::remove_file(run.folder.joined(index));
                }
            }
            placed
        }
    })
    .await;
    match written {
        Ok(bytes) => {
            run.shared.finishing(Some(1.0));
            Ok(Some(bytes))
        }
        Err(AssembleError::Finish { cause, .. })
            if cause.is_cancelled() && run.shared.is_paused() =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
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

/// Carries the operations out, one after the other.
async fn operate(run: &Run, router: &MediaRouter, ops: Vec<MediaOp>) -> Result<(), MediaError> {
    let count = ops.len() as f32;
    for (before, op) in ops.into_iter().enumerate() {
        let before = before as f32;
        let sink = |done: Done| {
            run.shared.finishing(match done {
                Done::Fraction(done) => Some((before + done) / count),
                // How much there is to write is not known.
                Done::Bytes(_) => None,
            });
        };
        router.run(op, &sink, run.shared.cancel_token()).await?;
        run.shared.finishing(Some((before + 1.0) / count));
    }
    Ok(())
}
