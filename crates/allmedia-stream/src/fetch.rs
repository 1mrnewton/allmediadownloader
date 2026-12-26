//! Fetching: every piece of a stream into a folder.

use std::{
    io::{self, BufRead},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_hls::Playlist;
use allmedia_net::Net;
use tokio::{
    fs::{self, File},
    io::AsyncReadExt,
    sync::mpsc,
    task::JoinSet,
    time::MissedTickBehavior,
};

use crate::{
    Cancel, Decryptor, EncryptedPiece, Limits, PieceError, Progress, ProgressFn, StreamError,
    StreamRequest, Throttle,
    answer::{Failure, expect, is_web_page, refused, transport, with_retries},
    aside::aside,
    container::{self, Container},
    disk::{Disk, DiskIdle, PartFile},
    folder::FolderLock,
    pieces::{self, Layout, Piece},
    playlist,
    request::Sender,
    state::{self, Entry, StateFile},
};

/// How often progress is reported while bytes arrive and no piece ends.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// How much of two files is compared at a time.
const COMPARE_BUFFER: usize = 64 * 1024;

/// How a fetch behaves. Start from [`FetchOptions::default`] and change
/// what differs.
#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// The most pieces downloaded at the same time, and so the most
    /// requests in flight. The default is 6.
    pub parallel: usize,
    /// How many more times a piece is asked for after a try failed. The
    /// default is 3, which makes four tries. This is on top of the client's
    /// own retries of a request that never got an answer.
    pub piece_retries: u32,
    /// The wait before the first of those retries. It doubles each time, up
    /// to ten seconds. The default is 250 ms.
    pub retry_delay: Duration,
    /// How long to wait for another fetch to leave the folder. The default
    /// is ten seconds. One that was just dropped still has the disk work it
    /// had begun to end, and on a busy disk that can take seconds.
    pub folder_wait: Duration,
    /// What the server may make the fetch do.
    pub limits: Limits,
    /// Told how far the fetch is.
    pub progress: Option<ProgressFn>,
    /// Stops the fetch from outside.
    pub cancel: Cancel,
    /// A speed limit shared with other downloads.
    pub throttle: Option<Arc<dyn Throttle>>,
    /// Decrypts streams under ordinary AES-128 encryption. Without one,
    /// such a stream is refused.
    pub decryptor: Option<Arc<dyn Decryptor>>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            parallel: 6,
            piece_retries: 3,
            retry_delay: Duration::from_millis(250),
            folder_wait: Duration::from_secs(10),
            limits: Limits::default(),
            progress: None,
            cancel: Cancel::new(),
            throttle: None,
            decryptor: None,
        }
    }
}

/// When the segments of one period of a DASH track play.
///
/// The times in the segments are on a clock of their own, which may start
/// again with a period. The manifest says how it stands to the clock of the
/// whole stream, which all tracks share.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct PeriodTimes {
    /// The period's first segment, as an index into [`Fetched::segments`].
    pub first: usize,
    /// When the period starts in the whole stream, in seconds, when the
    /// manifest says.
    pub start: Option<f64>,
    /// What to add to a time in its segments to get the time in the whole
    /// stream, in seconds. `None` as for `start`.
    pub shift: Option<f64>,
}

/// A stream's pieces on disk, in playback order.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Fetched {
    /// The initialization section, when the stream has one (`EXT-X-MAP`, or
    /// `Initialization` in a DASH manifest).
    /// It goes before the first segment.
    pub init: Option<PathBuf>,
    /// Every segment, in the order the playlist lists them.
    pub segments: Vec<PathBuf>,
    /// What the pieces are.
    pub container: Container,
    /// How long the stream plays: the sum of its segments' durations.
    pub duration: Duration,
    /// Indexes into `segments`. Each names the first segment after an
    /// `EXT-X-DISCONTINUITY`, or of a later period of a DASH manifest: its
    /// encoding or timestamps do not carry on from the segment before.
    pub discontinuities: Vec<usize>,
    /// For a track of a DASH manifest the periods that have segments, in
    /// order. Empty for HLS.
    pub periods: Vec<PeriodTimes>,
    /// The size of all the pieces together.
    pub bytes: u64,
}

/// Downloads every piece of the media playlist at `request.url` into
/// `folder` and returns the files in playback order.
///
/// The folder is created if it is missing, and belongs to this one stream.
/// Each piece is written under a temporary name and renamed when it is
/// complete; a state file in the folder records the complete ones. A fetch
/// into a folder an earlier fetch left downloads only what is missing, and
/// downloads again any piece whose file is gone or not the recorded size.
///
/// A piece an earlier fetch left counts only if its whole link is still the
/// same. Links that are signed anew every time therefore bring everything
/// again, unless the caller says what the stream is with
/// [`StreamRequest::identity`].
///
/// Nothing partial comes back as success: either every piece is on disk, or
/// the result is an error and the complete pieces wait in the folder. A fetch
/// that ends before its first piece is complete leaves nothing: it removes
/// its own two files again, and the folder too if it was the one to create
/// it. [`Cancel`] names the two exceptions.
///
/// # Errors
///
/// - [`StreamError::Live`], [`StreamError::Encrypted`] and
///   [`StreamError::Drm`] for streams this crate does not download, each
///   before any piece is asked for.
/// - [`StreamError::Expired`] when the server refuses the playlist or a
///   piece with 401, 403 or 410. Plan again and fetch into the same folder,
///   with the same [`StreamRequest::identity`] as before.
/// - [`StreamError::Piece`] when a piece is still missing after its
///   retries, with the piece's number.
/// - [`StreamError::Busy`] when another fetch is writing into the folder and
///   does not leave it within [`FetchOptions::folder_wait`].
/// - [`StreamError::Cancelled`] when [`FetchOptions::cancel`] was used. By
///   then all work in the folder has ended, and its lock is given back.
/// - The errors of fetching and reading a playlist, and of the limits.
pub async fn fetch(
    net: &Net,
    request: &StreamRequest,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Fetched, StreamError> {
    let sender = Sender::new(net, request)?;
    let layout = tokio::select! {
        biased;
        () = options.cancel.cancelled() => return Err(StreamError::Cancelled),
        layout = read_playlist(&sender, request, options) => layout?,
    };
    download(sender, layout, folder, options).await
}

/// Fetches the playlist and lists its pieces.
async fn read_playlist(
    sender: &Sender,
    request: &StreamRequest,
    options: &FetchOptions,
) -> Result<Layout, StreamError> {
    let loaded = playlist::load(sender, &request.url, &options.limits).await?;
    let Playlist::Media(media) = loaded.playlist else {
        return Err(StreamError::NotMediaPlaylist);
    };
    let limits = options.limits.clone();
    let can_decrypt = options.decryptor.is_some();
    // An empty text says nothing about the stream.
    let stream = request.identity.clone().filter(|text| !text.is_empty());
    aside(move |_| pieces::layout(media, &limits, can_decrypt, stream.as_deref())).await
}

/// What a worker tells the task that runs the fetch.
#[derive(Debug)]
enum Event {
    /// A piece is complete under its final name, with this size.
    Done { index: usize, size: u64 },
    /// The last piece does not exist, and that is no fault: see
    /// [`Layout::last_may_be_missing`].
    Missing,
    /// The fetch cannot go on.
    Failed(StreamError),
}

/// What the workers share.
#[derive(Debug)]
struct Job {
    sender: Sender,
    folder: PathBuf,
    pieces: Vec<Piece>,
    /// Indexes into `pieces` that are not on disk yet, in playback order.
    todo: Vec<usize>,
    /// The next entry of `todo` nobody has taken.
    next: AtomicUsize,
    /// Set when the fetch has failed: no worker takes another piece.
    stopped: AtomicBool,
    /// See [`Progress::bytes`].
    bytes: AtomicU64,
    limits: Limits,
    retries: u32,
    retry_delay: Duration,
    throttle: Option<Arc<dyn Throttle>>,
    decryptor: Option<Arc<dyn Decryptor>>,
    /// See [`Layout::last_may_be_missing`].
    last_may_be_missing: bool,
}

/// Brings the pieces of `layout` into `folder`: what [`fetch`] promises,
/// from the moment it is known what to ask for.
pub(crate) async fn download(
    sender: Sender,
    layout: Layout,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Fetched, StreamError> {
    let lock = FolderLock::claim(folder, options.folder_wait, &options.cancel).await?;
    let ended = bring(sender, layout, folder, options, lock.clone()).await;
    // The last handle. With nothing complete in the folder, what this fetch
    // made there goes with it.
    lock.release().await;
    ended
}

/// The part of [`download`] in which the folder is this fetch's own. No disk
/// work is left when it returns.
async fn bring(
    sender: Sender,
    layout: Layout,
    folder: &Path,
    options: &FetchOptions,
    lock: FolderLock,
) -> Result<Fetched, StreamError> {
    let Layout {
        pieces,
        inits,
        mut duration,
        discontinuities,
        periods,
        last_may_be_missing,
    } = layout;

    // This function's own disk work. The workers get a handle of their own
    // below, so that this function can wait for theirs.
    let (own_disk, _) = Disk::new(lock.clone());
    let prepared = own_disk
        .run({
            let (folder, cancel) = (folder.to_owned(), options.cancel.clone());
            move || {
                let sizes = prepare(&folder, &pieces, &cancel);
                Ok((pieces, sizes))
            }
        })
        .await
        .map_err(|error| StreamError::io(folder, error))?;
    let (pieces, prepared) = prepared;
    let (mut sizes, file) = prepared?;
    let state = StateFile::new(folder, file, own_disk.clone());

    let todo: Vec<usize> = (0..pieces.len())
        .filter(|index| sizes[*index].is_none())
        .collect();
    let mut left = todo.len();
    let mut inits_left = todo.iter().take_while(|index| **index < inits).count();
    if inits_left == 0 {
        same_inits(&own_disk, folder, &pieces[..inits], &sizes, &options.cancel).await?;
    }
    let job = Arc::new(Job {
        sender,
        folder: folder.to_owned(),
        pieces,
        todo,
        next: AtomicUsize::new(0),
        stopped: AtomicBool::new(false),
        bytes: AtomicU64::new(sizes.iter().flatten().sum()),
        limits: options.limits.clone(),
        retries: options.piece_retries,
        retry_delay: options.retry_delay,
        throttle: options.throttle.clone(),
        decryptor: options.decryptor.clone(),
        last_may_be_missing: last_may_be_missing.is_some(),
    });

    let (events, mut inbox) = mpsc::unbounded_channel();
    let (disk, disk_idle): (Disk, DiskIdle) = Disk::new(lock);
    let mut workers = JoinSet::new();
    for _ in 0..options.parallel.max(1).min(left) {
        workers.spawn(work(Arc::clone(&job), events.clone(), disk.clone()));
    }
    drop(events);
    drop(disk);

    let mut report = Report {
        function: options.progress.as_ref(),
        total: job.pieces.len(),
        done: job.pieces.len() - left,
        last: None,
    };
    report.send(&job);

    let mut ticker = tokio::time::interval(PROGRESS_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut outcome = Ok(());
    while left > 0 {
        tokio::select! {
            biased;
            () = options.cancel.cancelled() => {
                outcome = Err(StreamError::Cancelled);
                break;
            }
            event = inbox.recv() => match event {
                Some(Event::Done { index, size }) => {
                    let piece = &job.pieces[index];
                    let entry = Entry { size, identity: piece.identity };
                    if let Err(error) = state.record(&piece.name, entry).await {
                        outcome = Err(StreamError::io(state.path(), error));
                        break;
                    }
                    sizes[index] = Some(size);
                    left -= 1;
                    report.done += 1;
                    report.send(&job);
                    if index < inits {
                        inits_left -= 1;
                        if inits_left == 0
                            && let Err(error) =
                                same_inits(&own_disk, folder, &job.pieces[..inits], &sizes, &options.cancel)
                                    .await
                        {
                            outcome = Err(error);
                            break;
                        }
                    }
                }
                Some(Event::Missing) => {
                    left -= 1;
                    report.total -= 1;
                    duration = duration.saturating_sub(last_may_be_missing.unwrap_or_default());
                    report.send(&job);
                }
                Some(Event::Failed(error)) => {
                    outcome = Err(error);
                    break;
                }
                // Every worker is gone and pieces are left: one of them
                // panicked, and the panic is passed on below. Whatever
                // happened, pieces are missing and this is no success.
                None => {
                    let reason = io::Error::other("the download stopped early");
                    outcome = Err(StreamError::io(folder, reason));
                    break;
                }
            },
            _ = ticker.tick() => report.send(&job),
        }
    }

    // Stop what is still running and wait until it has stopped, the work
    // on the blocking pool included, so nothing touches the folder after
    // this function returns.
    job.stopped.store(true, Ordering::SeqCst);
    workers.abort_all();
    while let Some(ended) = workers.join_next().await {
        if let Err(error) = ended
            && error.is_panic()
        {
            std::panic::resume_unwind(error.into_panic());
        }
    }
    disk_idle.wait().await;

    if outcome.is_err() {
        // A piece that got its final name while the others were being
        // stopped is complete: it is recorded like the rest.
        while let Ok(event) = inbox.try_recv() {
            if let Event::Done { index, size } = event {
                let piece = &job.pieces[index];
                let entry = Entry {
                    size,
                    identity: piece.identity,
                };
                if state.record(&piece.name, entry).await.is_ok() {
                    sizes[index] = Some(size);
                    report.done += 1;
                }
            }
        }
        // A temporary file can outlive the worker that was stopped while
        // creating it. Only pieces that were taken can have one.
        let taken = job.next.load(Ordering::SeqCst).min(job.todo.len());
        let left: Vec<PathBuf> = job.todo[..taken]
            .iter()
            .filter(|index| sizes[**index].is_none())
            .map(|index| part_path(&job.folder, &job.pieces[*index]))
            .collect();
        let _ = own_disk
            .run(move || {
                for path in left {
                    let _ = std::fs::remove_file(path);
                }
                Ok(())
            })
            .await;
        report.send(&job);
    }
    outcome?;

    // Without the last piece, if it turned out not to exist. Of several
    // initialization sections, all the same, the first stands for all.
    let on_disk = || {
        job.pieces
            .iter()
            .zip(&sizes)
            .filter(|(_, size)| size.is_some())
    };
    let path = |(piece, _): (&Piece, _)| folder.join(&piece.name);
    let init = on_disk().take(inits.min(1)).map(path).next();
    let segments: Vec<PathBuf> = on_disk().skip(inits).map(path).collect();
    let (Some(first), false) = (init.as_ref().or(segments.first()), segments.is_empty()) else {
        return Err(StreamError::NoSegments);
    };
    let head = read_head(first)
        .await
        .map_err(|error| StreamError::io(first, error))?;
    let spare = inits.min(1)..inits;
    Ok(Fetched {
        container: container::sniff(&head),
        init,
        segments,
        duration,
        discontinuities,
        periods,
        bytes: sizes[..spare.start]
            .iter()
            .chain(&sizes[spare.end..])
            .flatten()
            .sum(),
    })
}

/// Checks that initialization sections that came from different places are
/// the same, byte for byte: only one of them can go before the segments.
async fn same_inits(
    disk: &Disk,
    folder: &Path,
    inits: &[Piece],
    sizes: &[Option<u64>],
    cancel: &Cancel,
) -> Result<(), StreamError> {
    let Some((first, others)) = inits.split_first().filter(|(_, others)| !others.is_empty()) else {
        return Ok(());
    };
    const DIFFERENT: StreamError =
        StreamError::Unsupported("a stream whose initialization section changes part way through");
    if sizes[..inits.len()].iter().any(|size| *size != sizes[0]) {
        return Err(DIFFERENT);
    }
    let path = |piece: &Piece| folder.join(&piece.name);
    let (first, others) = (path(first), others.iter().map(path).collect::<Vec<_>>());
    let cancel = cancel.clone();
    let compared = disk
        .run(move || {
            for other in others {
                if cancel.is_cancelled() {
                    return Ok(Err(StreamError::Cancelled));
                }
                if !same_content(&first, &other)? {
                    return Ok(Err(DIFFERENT));
                }
            }
            Ok(Ok(()))
        })
        .await;
    compared.map_err(|error| StreamError::io(folder, error))?
}

/// Whether two files of the same size hold the same bytes. Blocks.
fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let mut a = io::BufReader::with_capacity(COMPARE_BUFFER, std::fs::File::open(a)?);
    let mut b = io::BufReader::with_capacity(COMPARE_BUFFER, std::fs::File::open(b)?);
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        let length = left.len().min(right.len());
        if length == 0 {
            return Ok(left.len() == right.len());
        }
        if left[..length] != right[..length] {
            return Ok(false);
        }
        a.consume(length);
        b.consume(length);
    }
}

/// Finds the pieces an earlier fetch left complete, and starts the state
/// file with them. Returns the size of each piece that is there, and the
/// file. Until the new state file is in its place nothing has changed.
///
/// Blocks: call it through [`Disk::run`].
fn prepare(
    folder: &Path,
    pieces: &[Piece],
    cancel: &Cancel,
) -> Result<(Vec<Option<u64>>, std::fs::File), StreamError> {
    let failed = |error| StreamError::io(folder.join(state::FILE_NAME), error);
    let saved = state::load(folder).map_err(failed)?;

    // A piece is taken as complete only if the state file says so for this
    // very piece and its file is there with exactly the recorded size.
    let mut sizes: Vec<Option<u64>> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        // A long stream on a slow disk takes a while here.
        if cancel.is_cancelled() {
            return Err(StreamError::Cancelled);
        }
        let recorded = saved
            .get(&piece.name)
            .filter(|entry| entry.identity == piece.identity)
            .filter(|entry| file_size(&folder.join(&piece.name)) == Some(entry.size));
        sizes.push(recorded.map(|entry| entry.size));
    }
    let kept = pieces.iter().zip(&sizes).filter_map(|(piece, size)| {
        let entry = Entry {
            size: (*size)?,
            identity: piece.identity,
        };
        Some((piece.name.as_str(), entry))
    });
    let file = state::start(folder, kept).map_err(failed)?;
    Ok((sizes, file))
}

/// Whether an earlier fetch left complete pieces in `folder` that are none of
/// `pieces`: a fetch of these would drop them. Changes nothing.
///
/// Blocks.
pub(crate) fn holds_others(folder: &Path, pieces: &[Piece]) -> Result<bool, StreamError> {
    let failed = |error| StreamError::io(folder.join(state::FILE_NAME), error);
    let mut saved = state::load(folder).map_err(failed)?;
    for piece in pieces {
        if saved
            .get(&piece.name)
            .is_some_and(|entry| entry.identity == piece.identity)
        {
            saved.remove(&piece.name);
        }
    }
    let mut others = saved.iter();
    Ok(others.any(|(name, entry)| file_size(&folder.join(name)) == Some(entry.size)))
}

/// Calls the caller's progress function, and only when something changed.
struct Report<'a> {
    function: Option<&'a ProgressFn>,
    total: usize,
    done: usize,
    last: Option<Progress>,
}

impl Report<'_> {
    fn send(&mut self, job: &Job) {
        let Some(function) = self.function else {
            return;
        };
        let progress = Progress {
            pieces_done: self.done,
            pieces_total: self.total,
            bytes: job.bytes.load(Ordering::SeqCst),
        };
        if self.last != Some(progress) {
            self.last = Some(progress);
            function.call(progress);
        }
    }
}

/// One worker: takes the next piece nobody has taken until none is left.
async fn work(job: Arc<Job>, events: mpsc::UnboundedSender<Event>, disk: Disk) {
    while !job.stopped.load(Ordering::SeqCst) {
        let taken = job.next.fetch_add(1, Ordering::SeqCst);
        let Some(&index) = job.todo.get(taken) else {
            return;
        };
        if let Err(error) = fetch_piece(&job, index, &events, &disk).await {
            job.stopped.store(true, Ordering::SeqCst);
            let _ = events.send(Event::Failed(error));
            return;
        }
    }
}

/// Brings the piece at `index` to disk under its final name, trying again
/// as often as the options allow. The piece is announced on `events` the
/// moment it has its name.
async fn fetch_piece(
    job: &Arc<Job>,
    index: usize,
    events: &mpsc::UnboundedSender<Event>,
    disk: &Disk,
) -> Result<(), StreamError> {
    let id = job.pieces[index].id;
    let brought = with_retries(id, job.retries, job.retry_delay, || {
        try_piece(job, index, events, disk)
    });
    match brought.await {
        Err(StreamError::Piece {
            cause: PieceError::Status(404),
            ..
        }) if job.last_may_be_missing && index + 1 == job.pieces.len() => {
            let _ = events.send(Event::Missing);
            Ok(())
        }
        result => result,
    }
}

/// Where a piece is written until it is complete.
fn part_path(folder: &Path, piece: &Piece) -> PathBuf {
    folder.join(format!("{}.part", piece.name))
}

/// One try: the request, the body into the temporary file, the checks, the
/// rename.
async fn try_piece(
    job: &Arc<Job>,
    index: usize,
    events: &mpsc::UnboundedSender<Event>,
    disk: &Disk,
) -> Result<(), Failure> {
    let piece = &job.pieces[index];
    let request = job.sender.piece(&piece.url, piece.range);
    let mut response = match job.sender.net().send_builder(request).await {
        Ok(response) => response,
        Err(error) => return Err(refused(piece.id, error)),
    };
    if piece.refuse_page && is_web_page(&response) {
        return Err(Failure::Final(PieceError::WebPage));
    }
    let expected = expect(piece.range, &response, job.limits.max_piece_bytes)?;

    let part = part_path(&job.folder, piece);
    let failed = |error: io::Error| Failure::Stop(StreamError::io(&part, error));
    let mut file = PartFile::create(part.clone(), disk).await.map_err(failed)?;
    let mut counted = Counted::new(&job.bytes);

    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => return Err(Failure::Retry(transport(error))),
        };
        let bytes = chunk.len() as u64;
        // Checked before the chunk is written: the file never holds more
        // than the piece may have.
        if counted.bytes + bytes > expected.most {
            return Err(Failure::Final(PieceError::TooLarge {
                limit: expected.most,
            }));
        }
        let total = counted.add(bytes);
        if let Some(limit) = job.limits.max_total_bytes
            && total > limit
        {
            return Err(Failure::Stop(StreamError::TooLarge { piece: None, limit }));
        }
        if let Some(throttle) = &job.throttle {
            throttle.consume(bytes).await;
        }
        file.write(&chunk).await.map_err(failed)?;
    }
    // The answer is read to its end: the host slot is free for the next
    // piece while this one is finished on disk.
    drop(response);

    // No piece of a stream is empty. An answer without a byte is a server
    // that had nothing to give this time, whatever its headers said.
    if counted.bytes == 0 {
        return Err(Failure::Retry(PieceError::Empty));
    }
    if let Some(exact) = expected.exact
        && counted.bytes != exact
    {
        return Err(Failure::Retry(PieceError::Short {
            expected: exact,
            received: counted.bytes,
        }));
    }
    // On disk before the piece gets its final name: a name the state file
    // lists never stands for bytes that were still on their way.
    file.close().await.map_err(failed)?;

    let mut size = counted.bytes;
    if let (Some(key), Some(decryptor)) = (&piece.key, &job.decryptor) {
        let encrypted = EncryptedPiece {
            piece: piece.id,
            path: file.path(),
            key_uri: &key.uri,
            iv: key.iv,
            sequence: key.sequence,
        };
        decryptor
            .decrypt(encrypted)
            .await
            .map_err(|error| Failure::Final(PieceError::Decrypt(error)))?;
        size = fs::metadata(file.path()).await.map_err(failed)?.len();
    }

    // The rename, the count and the announcement are one step on the
    // blocking pool: a fetch that is stopped right here still learns of
    // the piece if it got its name, and never if it did not.
    let received = counted.hand_over();
    let settle = {
        let job = Arc::clone(job);
        let events = events.clone();
        move |renamed: &io::Result<()>| {
            if renamed.is_ok() {
                job.bytes.fetch_add(size, Ordering::SeqCst);
                let _ = events.send(Event::Done { index, size });
            }
            job.bytes.fetch_sub(received, Ordering::SeqCst);
        }
    };
    file.rename(job.folder.join(&piece.name), settle)
        .await
        .map_err(failed)
}

/// The bytes of one try, counted into the fetch's total as they arrive and
/// taken out again if the try does not end with a complete piece.
struct Counted<'a> {
    total: &'a AtomicU64,
    bytes: u64,
    kept: bool,
}

impl<'a> Counted<'a> {
    fn new(total: &'a AtomicU64) -> Self {
        Self {
            total,
            bytes: 0,
            kept: false,
        }
    }

    /// Counts `bytes` more and returns the fetch's new total.
    fn add(&mut self, bytes: u64) -> u64 {
        self.bytes += bytes;
        self.total.fetch_add(bytes, Ordering::SeqCst) + bytes
    }

    /// Ends the counting here without taking the bytes out, and returns
    /// how many there were. Whoever calls this settles the total.
    fn hand_over(mut self) -> u64 {
        self.kept = true;
        self.bytes
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        if !self.kept {
            self.total.fetch_sub(self.bytes, Ordering::SeqCst);
        }
    }
}

/// The size of the file at `path`, if there is a file.
fn file_size(path: &Path) -> Option<u64> {
    let metadata = std::fs::metadata(path).ok()?;
    metadata.is_file().then_some(metadata.len())
}

/// The first bytes of a piece, for telling what it is.
async fn read_head(path: &Path) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(container::HEAD_BYTES);
    let file = File::open(path).await?;
    file.take(container::HEAD_BYTES as u64)
        .read_to_end(&mut head)
        .await?;
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_try_gives_its_bytes_back_and_a_complete_one_is_handed_over() {
        let total = AtomicU64::new(1000);
        {
            let mut failed = Counted::new(&total);
            assert_eq!(failed.add(300), 1300);
            assert_eq!(failed.add(50), 1350);
        }
        assert_eq!(total.load(Ordering::SeqCst), 1000);

        let mut complete = Counted::new(&total);
        complete.add(320);
        assert_eq!(complete.hand_over(), 320);
        // Decrypted on the way: 16 bytes of padding are gone.
        total.fetch_add(304, Ordering::SeqCst);
        total.fetch_sub(320, Ordering::SeqCst);
        assert_eq!(total.load(Ordering::SeqCst), 1304);
    }
}
