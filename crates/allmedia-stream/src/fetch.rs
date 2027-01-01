//! Fetching: every piece of a stream into a folder.

use std::{
    collections::HashMap,
    io::{self, BufRead},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_hls::Playlist;
use allmedia_net::Net;
use tokio::{fs::File, io::AsyncReadExt, sync::mpsc, task::JoinSet, time::MissedTickBehavior};

use crate::{
    Cancel, Connections, Decryptor, Limits, NoRoom, PieceId, Progress, ProgressFn, Room, Sizes,
    StreamError, StreamRequest, Taken, Throttle,
    aside::aside,
    container::{self, Container},
    disk::{Disk, DiskIdle},
    folder::FolderLock,
    parts::{self, Partial, WORTH_KEEPING, part_name},
    pieces::{self, Layout, Piece},
    playlist,
    request::Sender,
    state::{self, Entry, StateFile},
    work::{Event, Job, Start, file_size, work},
};

/// How often progress is reported while bytes arrive and no piece ends.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// How much of two files is compared at a time.
const COMPARE_BUFFER: usize = 64 * 1024;
/// The disk is asked about again when the stream turns out to be larger by a
/// fiftieth and this.
const ROOM_STEP: u64 = 1024 * 1024;

/// How a fetch behaves. Start from [`FetchOptions::default`] and change
/// what differs.
#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// The most pieces downloaded at the same time, and so the most
    /// requests in flight. The default is 6. The key of an encrypted stream is
    /// asked for beside them, so that pieces which need no new one go on
    /// however long that takes. Pieces and keys together are never more than
    /// twice as many requests, and the client's own limit for a host holds for
    /// all of them.
    pub parallel: usize,
    /// Connections this fetch shares with others. Each of its requests waits
    /// for one, that for the playlist included and those for keys not. Without
    /// it, only `parallel` counts.
    pub connections: Option<Connections>,
    /// How many more times a piece is asked for after a try failed. Only
    /// failures in a row count: a try that brought more of the piece than
    /// there was begins anew. The default is 6, and with the waits of
    /// [`retry_delay`](Self::retry_delay) a server may be away for a quarter of
    /// a minute. This is on top of the client's own retries of a request that
    /// never got an answer, and of the time those take.
    ///
    /// A server that is there and has no such piece (404, or an answer without
    /// a byte) is asked again three times at most. One that turns requests away
    /// (429 or 503) is asked by one worker for all of them, for as long as
    /// anything arrives for the others. Once nothing does, three such tries in
    /// a row are the end, for the whole fetch and not for each piece. And one
    /// that asks for a longer wait than the client sits out is not asked again
    /// at all: see [`StreamError::RateLimited`].
    pub piece_retries: u32,
    /// How often what has arrived of a piece that takes long is synced to the
    /// disk and noted, so that the next fetch goes on from there if the
    /// process is killed. The default is two seconds. It is done less often on
    /// a disk that takes long over it, and only for pieces that can be gone on
    /// with.
    pub sync_every: Duration,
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
    /// Asked whether the stream fits on the disk.
    pub room: Option<Arc<dyn Room>>,
    /// What the master playlist says about the stream, in bits per second.
    /// The average is better than the peak. The disk is asked for room by it
    /// before anything is measured. A DASH manifest says it by itself.
    pub bandwidth: Option<u64>,
    /// Decrypts streams under ordinary AES-128 encryption. Without one,
    /// such a stream is refused.
    pub decryptor: Option<Arc<dyn Decryptor>>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            parallel: 6,
            connections: None,
            piece_retries: 6,
            sync_every: Duration::from_secs(2),
            retry_delay: Duration::from_millis(250),
            folder_wait: Duration::from_secs(10),
            limits: Limits::default(),
            progress: None,
            cancel: Cancel::new(),
            throttle: None,
            room: None,
            bandwidth: None,
            decryptor: None,
        }
    }
}

impl FetchOptions {
    /// Waits for a connection for one request, if they are shared.
    pub(crate) async fn connection(&self) -> Option<Taken> {
        match &self.connections {
            Some(all) => Some(all.take(1).await),
            None => None,
        }
    }

    /// Accounts for bytes that arrived, and waits until they are let through.
    pub(crate) async fn consume(&self, bytes: u64) {
        if let Some(throttle) = &self.throttle {
            throttle.consume(bytes).await;
        }
    }

    /// Fetches a text with `read`, in its turn and under the speed limit.
    /// `size` is how many bytes that brought.
    pub(crate) async fn metered<T>(
        &self,
        read: impl Future<Output = Result<T, StreamError>>,
        size: impl FnOnce(&T) -> u64,
    ) -> Result<T, StreamError> {
        let connection = self.connection().await;
        self.consume(0).await;
        let read = read.await?;
        drop(connection);
        self.consume(size(&read)).await;
        Ok(read)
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
    /// When the period ends in the whole stream, in seconds, when the
    /// manifest says. Its list can go on for longer: segments that begin after
    /// this are fetched like all others, and are no part of what plays.
    pub end: Option<f64>,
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
/// the result is an error and the complete pieces wait in the folder. So does
/// what there is of the others, if the server sends parts of files and says
/// by what a file can be known again (a strong `ETag` or a `Last-Modified`):
/// the next fetch asks for the rest of those alone. A fetch that ends before
/// its first segment is complete, and with less than 64 KiB of others,
/// leaves nothing, unless it went on from an earlier one: it removes its own files again, and the folder too if it was
/// the one to create it. [`Cancel`] names the two exceptions.
///
/// # Errors
///
/// - [`StreamError::Live`], [`StreamError::Encrypted`] and
///   [`StreamError::Drm`] for streams this crate does not download, each
///   before any piece is asked for.
/// - [`StreamError::Expired`] when the server refuses the playlist or a
///   piece with 401, 403 or 410. Plan again and fetch into the same folder,
///   with the same [`StreamRequest::identity`] as before.
/// - [`StreamError::RateLimited`] when a server wants to be left alone for now.
///   Pieces it still sends to other workers, and those of other servers that
///   come before the one it refused, are brought first. Fetch into the same
///   folder when the time is over.
/// - [`StreamError::Piece`] when a piece is still missing after its
///   retries, with the piece's number.
/// - [`StreamError::Busy`] when another fetch is writing into the folder and
///   does not leave it within [`FetchOptions::folder_wait`].
/// - [`StreamError::NoRoom`] when [`FetchOptions::room`] says that the disk
///   has no room for the stream.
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
pub(crate) async fn read_playlist(
    sender: &Sender,
    request: &StreamRequest,
    options: &FetchOptions,
) -> Result<Layout, StreamError> {
    let load = playlist::load(sender, &request.url, &options.limits);
    let loaded = options.metered(load, |loaded| loaded.bytes).await?;
    let Playlist::Media(media) = loaded.playlist else {
        return Err(StreamError::NotMediaPlaylist);
    };
    let limits = options.limits.clone();
    let can_decrypt = options.decryptor.is_some();
    // An empty text says nothing about the stream.
    let stream = request.identity.clone().filter(|text| !text.is_empty());
    aside(move |_| pieces::layout(media, &limits, can_decrypt, stream.as_deref())).await
}

/// What a folder holds of a stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Kept {
    /// The bytes of the complete pieces, and of the beginnings of others that
    /// a fetch can go on with.
    pub bytes: u64,
    /// How many pieces are complete.
    pub pieces: usize,
}

/// Looks up what a fetch into `folder` would find there: also after a crash,
/// when no fetch was there to say it. It counts if the stream is still the
/// same, which only a fetch can tell. Changes nothing.
///
/// Blocks.
///
/// # Errors
///
/// When the files that say it cannot be read. A folder without them has
/// nothing.
pub fn kept(folder: &Path) -> io::Result<Kept> {
    let mut kept = Kept::default();
    let complete = state::load(folder)?;
    for (name, entry) in &complete {
        if file_size(&folder.join(name)) == Some(entry.size) {
            kept.bytes += entry.size;
            kept.pieces += 1;
        }
    }
    for (name, part) in parts::load(folder)? {
        if !complete.contains_key(&name) {
            kept.bytes += part.bytes;
        }
    }
    Ok(kept)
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
        bandwidth,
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
    let Prepared {
        mut sizes,
        parts,
        file,
    } = prepared?;
    let state = StateFile::new(folder, file, own_disk.clone());

    let todo: Vec<usize> = (0..pieces.len())
        .filter(|index| sizes[*index].is_none())
        .collect();
    let mut left = todo.len();
    let mut inits_left = todo.iter().take_while(|index| **index < inits).count();
    if inits_left == 0 {
        same_inits(&own_disk, folder, &pieces[..inits], &sizes, &options.cancel).await?;
    }

    let seconds = pieces.iter().map(|piece| piece.seconds);
    let mut estimate = Sizes::new(seconds, bandwidth.or(options.bandwidth));
    for (index, piece) in pieces.iter().enumerate() {
        let part = parts.get(&index).map(|part| part.total);
        let range = piece.range.map(|range| range.length);
        if let Some(size) = sizes[index].or(part).or(range) {
            estimate.settle(index, size);
        }
    }
    let start = Start {
        pieces,
        todo,
        complete: sizes.iter().flatten().sum(),
        parts,
        sizes: estimate,
        last_may_be_missing: last_may_be_missing.is_some(),
    };
    let job = Arc::new(Job::new(sender, folder.to_owned(), options, start));
    // Asked before the first piece, and before anything in the folder changes.
    let mut room = RoomCheck::new(options.room.as_deref());
    if left > 0 {
        room.look(&job).await?;
        forget_parts(&own_disk, &job).await?;
    }

    let (events, mut inbox) = mpsc::unbounded_channel();
    let (disk, disk_idle): (Disk, DiskIdle) = Disk::new(lock);
    let mut workers = JoinSet::new();
    for _ in 0..job.workers {
        workers.spawn(work(Arc::clone(&job), events.clone(), disk.clone()));
    }
    drop(events);
    drop(disk);

    let mut report = Report {
        function: options.progress.as_ref(),
        total: job.pieces.len(),
        done: job.pieces.len() - left,
        kept: sizes.iter().flatten().sum(),
        is_over: false,
        last: None,
    };
    report.send(&job);

    let mut ticker = tokio::time::interval(PROGRESS_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut outcome = Ok(());
    while left > 0 {
        if let Err(error) = room.look(&job).await {
            outcome = Err(error);
            break;
        }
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
                    job.sizes().settle(index, size);
                    job.unlist(index);
                    left -= 1;
                    report.done += 1;
                    report.kept += size;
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
                Some(Event::Missing { index }) => {
                    job.sizes().leave_out(index);
                    job.unlist(index);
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
    // this function returns. The workers stop by themselves: each has its
    // piece to put away.
    job.halt.cancel();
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
                    job.sizes().settle(index, size);
                    report.done += 1;
                    report.kept += size;
                }
            }
        }
        // Not kept open: the file may go.
        drop(state);
        let has_segment = sizes[inits..].iter().any(Option::is_some);
        match put_away(&own_disk, &job, &sizes, has_segment).await {
            Some(bytes) => report.kept += bytes,
            None => (report.kept, report.done) = (0, 0),
        }
        report.is_over = true;
        // What is not kept is not there any more.
        job.bytes.store(report.kept, Ordering::SeqCst);
        report.send(&job);
    }
    outcome?;
    // Everything on it has its final name by now. If it stays, nothing bears it
    // out.
    let _ = own_disk
        .run({
            let folder = folder.to_owned();
            move || parts::remove(&folder)
        })
        .await;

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

/// Takes the beginnings that are of no use for this stream off the list, and
/// removes their files.
async fn forget_parts(disk: &Disk, job: &Arc<Job>) -> Result<(), StreamError> {
    let job = Arc::clone(job);
    let folder = job.folder.clone();
    let failed = |error| StreamError::io(folder.join(parts::FILE_NAME), error);
    let removed = disk.run(move || {
        let listed = parts::load(&job.folder)?;
        let used = job.parts();
        let used: HashMap<&str, &Partial> = (used.iter())
            .map(|(index, part)| (job.pieces[*index].name.as_str(), part))
            .collect();
        parts::save(&job.folder, used.iter().map(|(name, part)| (*name, *part)))?;
        for name in listed
            .keys()
            .filter(|name| !used.contains_key(name.as_str()))
        {
            let _ = std::fs::remove_file(job.folder.join(part_name(name)));
        }
        Ok(())
    });
    removed.await.map_err(failed)
}

/// Lists what is there of pieces that are not complete, and removes what is of
/// no use. Returns how many bytes are kept that way. `None` when there is next
/// to nothing: then an initialization section goes too.
async fn put_away(
    disk: &Disk,
    job: &Arc<Job>,
    sizes: &[Option<u64>],
    has_segment: bool,
) -> Option<u64> {
    // A temporary file can be left by a try that failed, or by the work of a
    // decryptor. Only pieces that were taken can have one.
    let mut useless: Vec<usize> = (job.queue.taken().iter().copied())
        .filter(|index| sizes[*index].is_none())
        .collect();
    let parts = std::mem::take(&mut *job.parts());
    let bytes: u64 = parts.values().map(|part| part.bytes).sum();
    let job = Arc::clone(job);
    // One that is all there still has to be decrypted, and that is all.
    let is_whole = |(index, part): (&usize, &Partial)| {
        part.is_whole() && matches!(job.pieces[*index].id, PieceId::Segment(_))
    };
    // Whoever goes on in small steps gets there too.
    let is_step = job.goes_on && bytes > 0;
    let is_worth_it =
        bytes >= WORTH_KEEPING || is_step || has_segment || parts.iter().any(is_whole);
    let complete: Vec<usize> = (0..sizes.len()).filter(|i| sizes[*i].is_some()).collect();
    let kept = disk.run(move || {
        let list = (parts.iter())
            .filter(|_| is_worth_it)
            .map(|(index, part)| (job.pieces[*index].name.as_str(), part));
        let saved = parts::save(&job.folder, list);
        let is_kept = is_worth_it && saved.is_ok();
        if is_kept {
            useless.retain(|index| !parts.contains_key(index));
        } else {
            useless.extend(parts.keys());
            let _ = parts::remove(&job.folder);
        }
        for index in useless {
            let _ = std::fs::remove_file(job.part_path(index));
        }
        if !is_worth_it {
            // First the file that lists them, so that it never says too much.
            state::start(&job.folder, std::iter::empty())?;
            for index in complete {
                let _ = std::fs::remove_file(job.folder.join(&job.pieces[index].name));
            }
            return Ok(None);
        }
        Ok(Some(if is_kept { bytes } else { 0 }))
    });
    kept.await.unwrap_or(Some(0))
}

/// Asks whether the disk has room for the stream.
struct RoomCheck<'a> {
    room: Option<&'a dyn Room>,
    /// The size that was asked about last.
    asked: Option<u64>,
}

impl<'a> RoomCheck<'a> {
    fn new(room: Option<&'a dyn Room>) -> Self {
        Self { room, asked: None }
    }

    /// Asks the first time, and when the stream is larger than it seemed the
    /// last time.
    async fn look(&mut self, job: &Job) -> Result<(), StreamError> {
        let Some(room) = self.room else {
            return Ok(());
        };
        let there = job.bytes.load(Ordering::SeqCst);
        let total = job.sizes().estimate().least.max(there);
        let grown = |asked: u64| total > asked + asked / 50 + ROOM_STEP;
        if !self.asked.is_none_or(grown) {
            return Ok(());
        }
        self.asked = Some(total);
        let checked = room.check(total, there).await;
        checked.map_err(|NoRoom { needed, free }| StreamError::NoRoom { needed, free })
    }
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

/// What an earlier fetch left.
struct Prepared {
    /// The size of each piece that is complete.
    sizes: Vec<Option<u64>>,
    /// The beginnings of others, by their index.
    parts: HashMap<usize, Partial>,
    /// The new state file.
    file: std::fs::File,
}

/// Finds the pieces an earlier fetch left complete or began, and starts the
/// state file with the complete ones. Until the new state file is in its
/// place nothing has changed.
///
/// Blocks: call it through [`Disk::run`].
fn prepare(folder: &Path, pieces: &[Piece], cancel: &Cancel) -> Result<Prepared, StreamError> {
    let failed = |error| StreamError::io(folder.join(state::FILE_NAME), error);
    let saved = state::load(folder).map_err(failed)?;
    // They cost no more than a few bytes that come twice.
    let mut begun = parts::load(folder).unwrap_or_default();
    let mut parts = HashMap::new();

    // A piece is taken as complete only if the state file says so for this
    // very piece and its file is there with exactly the recorded size.
    let mut sizes: Vec<Option<u64>> = Vec::with_capacity(pieces.len());
    for (index, piece) in pieces.iter().enumerate() {
        // A long stream on a slow disk takes a while here.
        if cancel.is_cancelled() {
            return Err(StreamError::Cancelled);
        }
        let recorded = saved
            .get(&piece.name)
            .filter(|entry| entry.identity == piece.identity)
            .filter(|entry| file_size(&folder.join(&piece.name)) == Some(entry.size));
        sizes.push(recorded.map(|entry| entry.size));
        let fits = |part: &Partial| {
            let length = piece.range.map(|range| range.length);
            part.identity == piece.identity && length.is_none_or(|length| length == part.total)
        };
        if recorded.is_none()
            && let Some(part) = begun.remove(&piece.name).filter(fits)
        {
            parts.insert(index, part);
        }
    }
    let kept = pieces.iter().zip(&sizes).filter_map(|(piece, size)| {
        let entry = Entry {
            size: (*size)?,
            identity: piece.identity,
        };
        Some((piece.name.as_str(), entry))
    });
    let file = state::start(folder, kept).map_err(failed)?;
    Ok(Prepared { sizes, parts, file })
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
    /// The bytes of the complete pieces; at the end, all that is kept.
    kept: u64,
    is_over: bool,
    last: Option<Progress>,
}

impl Report<'_> {
    fn send(&mut self, job: &Job) {
        let Some(function) = self.function else {
            return;
        };
        let bytes = job.bytes.load(Ordering::SeqCst);
        let estimate = job.sizes().estimate();
        let listed = if self.is_over { 0 } else { job.listed_bytes() };
        let progress = Progress {
            pieces_done: self.done,
            pieces_total: self.total,
            bytes,
            // A piece that starts over gives its bytes back a moment before
            // its line is taken off the list.
            kept: (self.kept + listed).min(bytes),
            total: estimate.total.map(|total| total.max(bytes)),
            estimated: estimate.estimated,
            active: job.active.load(Ordering::SeqCst),
        };
        if self.last != Some(progress) {
            self.last = Some(progress);
            function.call(progress);
        }
    }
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
    use std::sync::Mutex;

    use allmedia_net::NetConfig;
    use url::Url;

    use super::*;

    #[tokio::test]
    async fn what_is_kept_is_never_more_than_what_there_is() {
        let net = Net::new(&NetConfig::default()).expect("a client");
        let link = Url::parse("https://media.example/index.m3u8").expect("a url");
        let sender = Sender::new(&net, &StreamRequest::new(link)).expect("a valid request");
        let begun = Partial {
            bytes: 900,
            total: 1000,
            ..Partial::none(7)
        };
        let start = Start {
            pieces: Vec::new(),
            todo: Vec::new(),
            complete: 100,
            parts: HashMap::from([(1, begun)]),
            sizes: Sizes::new([], None),
            last_may_be_missing: false,
        };
        let job = Job::new(sender, PathBuf::new(), &FetchOptions::default(), start);
        let seen: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
        let function = ProgressFn::new({
            let seen = Arc::clone(&seen);
            move |now| seen.lock().expect("lock").push((now.bytes, now.kept))
        });
        let mut report = Report {
            function: Some(&function),
            total: 2,
            done: 1,
            kept: 100,
            is_over: false,
            last: None,
        };
        report.send(&job);
        // It starts over, and its line is still on the list.
        job.bytes.fetch_sub(900, Ordering::SeqCst);
        report.send(&job);
        assert_eq!(*seen.lock().expect("lock"), [(1000, 1000), (100, 100)]);
    }
}
