//! The workers of a fetch: one piece after the other, from the request to its
//! final name.
//!
//! A fetch that ends early asks its workers to stop and waits for them. Each
//! leaves what it has of its piece on disk if the server can send the rest
//! alone: see [`parts`](crate::parts).

use std::{
    collections::HashMap,
    error::Error,
    fs as blocking, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use allmedia_hls::ByteRange;
use allmedia_net::{NetError, NetResponse, header::IF_RANGE};
use tokio::{
    sync::{Semaphore, SemaphorePermit, mpsc},
    time::Instant,
};
use url::Url;

use crate::{
    Cancel, EncryptedPiece, FetchOptions, PieceError, Sizes, StreamError, Taken,
    aes::Aes128Error,
    answer::{Expected, Failure, Retries, expect, is_web_page, refused, transport, with_retries},
    crowd::{Crowd, Turn},
    disk::{Disk, PartFile},
    error::server_only,
    parts::{self, Partial, part_name},
    pieces::Piece,
    queue::{Queue, Refused, Served, Server},
    request::Sender,
};

/// How much of a piece the speed limit is asked about at a time.
const SLICE: usize = 16 * 1024;
/// A disk that is slow to sync is asked to less often: this many times as long
/// as it took passes until the next time.
const SYNC_REST: u32 = 10;

/// What a worker tells the task that runs the fetch.
#[derive(Debug)]
pub(crate) enum Event {
    /// A piece is complete under its final name, with this size.
    Done { index: usize, size: u64 },
    /// The last piece does not exist, and that is no fault: see
    /// [`Layout::last_may_be_missing`](crate::pieces::Layout::last_may_be_missing).
    Missing { index: usize },
    /// The fetch cannot go on.
    Failed(StreamError),
}

/// What the workers share.
#[derive(Debug)]
pub(crate) struct Job {
    pub(crate) sender: Sender,
    pub(crate) folder: PathBuf,
    pub(crate) pieces: Vec<Piece>,
    /// Those that are not on disk yet.
    pub(crate) queue: Queue,
    /// How many bring them.
    pub(crate) workers: usize,
    /// The requests of theirs that are turned away.
    crowd: Crowd,
    /// Set when the fetch ends early: no worker takes another piece, and each
    /// leaves the one it has.
    pub(crate) halt: Cancel,
    /// See [`Progress::bytes`](crate::Progress::bytes).
    pub(crate) bytes: AtomicU64,
    /// See [`Progress::active`](crate::Progress::active).
    pub(crate) active: AtomicUsize,
    sizes: Mutex<Sizes>,
    /// By the index of the piece, what is on disk of those that nobody is
    /// bringing at the moment. `bytes` has it.
    parts: Mutex<HashMap<usize, Partial>>,
    /// By the index of the piece, how much of it the list in the folder
    /// speaks of: see [`parts::add`].
    listed: Mutex<HashMap<usize, u64>>,
    /// Held while the list is written.
    list: Mutex<()>,
    /// Whether it began with something of an earlier one.
    pub(crate) goes_on: bool,
    /// As many as [`FetchOptions::parallel`] says: see [`Place`].
    places: Semaphore,
    pub(crate) options: FetchOptions,
    pub(crate) last_may_be_missing: bool,
}

/// What a fetch begins with.
#[derive(Debug)]
pub(crate) struct Start {
    pub(crate) pieces: Vec<Piece>,
    /// Indexes into `pieces` that are not on disk yet, in playback order.
    pub(crate) todo: Vec<usize>,
    /// The size of the complete pieces.
    pub(crate) complete: u64,
    /// The beginnings of others, by their index.
    pub(crate) parts: HashMap<usize, Partial>,
    pub(crate) sizes: Sizes,
    pub(crate) last_may_be_missing: bool,
}

impl Job {
    pub(crate) fn new(
        sender: Sender,
        folder: PathBuf,
        options: &FetchOptions,
        start: Start,
    ) -> Self {
        let in_parts: u64 = start.parts.values().map(|part| part.bytes).sum();
        let listed = start.parts.iter().map(|(index, part)| (*index, part.bytes));
        let listed = listed.collect();
        let workers = workers(&start, options.parallel);
        Self {
            goes_on: !start.parts.is_empty(),
            sender,
            folder,
            pieces: start.pieces,
            queue: Queue::new(start.todo, workers),
            workers,
            crowd: Crowd::default(),
            halt: Cancel::new(),
            bytes: AtomicU64::new(start.complete + in_parts),
            active: AtomicUsize::new(0),
            sizes: Mutex::new(start.sizes),
            parts: Mutex::new(start.parts),
            listed: Mutex::new(listed),
            list: Mutex::new(()),
            places: Semaphore::new(options.parallel.clamp(1, Semaphore::MAX_PERMITS)),
            options: options.clone(),
            last_may_be_missing: start.last_may_be_missing,
        }
    }

    /// Waits until a piece may be asked for.
    async fn place(&self) -> Result<Place<'_>, Failure> {
        self.until_halt(async {
            // Never closed, so there is always one.
            let own = self.places.acquire().await.ok();
            let connection = self.options.connection().await;
            Place {
                _active: Active::new(&self.active),
                _connection: connection,
                _own: own,
            }
        })
        .await
    }

    pub(crate) fn sizes(&self) -> MutexGuard<'_, Sizes> {
        self.sizes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn parts(&self) -> MutexGuard<'_, HashMap<usize, Partial>> {
        self.parts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where a piece is written until it is complete.
    pub(crate) fn part_path(&self, index: usize) -> PathBuf {
        self.folder.join(part_name(&self.pieces[index].name))
    }

    fn listed(&self) -> MutexGuard<'_, HashMap<usize, u64>> {
        self.listed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The bytes of pieces that are not complete which the next fetch would
    /// find if this one were cut off now.
    pub(crate) fn listed_bytes(&self) -> u64 {
        self.listed().values().sum()
    }

    /// The piece is complete, or does not exist.
    pub(crate) fn unlist(&self, index: usize) {
        self.listed().remove(&index);
    }

    /// Puts `part`, which was synced, on the list.
    async fn list(self: &Arc<Self>, index: usize, part: Partial, disk: &Disk) -> io::Result<()> {
        let bytes = part.bytes;
        let job = Arc::clone(self);
        let added = disk.run(move || {
            let _writing = job.list.lock().unwrap_or_else(PoisonError::into_inner);
            parts::add(&job.folder, &job.pieces[index].name, &part)
        });
        added.await?;
        match bytes {
            0 => self.unlist(index),
            _ => drop(self.listed().insert(index, bytes)),
        }
        Ok(())
    }

    /// Takes a piece off the list. Comes before the bytes that are on it
    /// change.
    async fn take_back(self: &Arc<Self>, index: usize, disk: &Disk) -> io::Result<()> {
        if !self.listed().contains_key(&index) {
            return Ok(());
        }
        let none = Partial::none(self.pieces[index].identity);
        self.list(index, none, disk).await
    }

    /// Gives up what is on disk of a piece. Its file stays for whoever
    /// writes it anew.
    async fn start_over(self: &Arc<Self>, index: usize, disk: &Disk) -> Result<(), Failure> {
        if let Some(part) = self.parts().remove(&index) {
            self.bytes.fetch_sub(part.bytes, Ordering::SeqCst);
        }
        let taken_back = self.take_back(index, disk).await;
        taken_back.map_err(|error| self.list_failed(error))
    }

    /// Leaves a piece as it is on disk: all there, and still encrypted.
    async fn keep_whole(
        self: &Arc<Self>,
        index: usize,
        file: PartFile,
        counted: Counted<'_>,
        disk: &Disk,
    ) {
        if file.keep().await.is_ok() {
            let identity = self.pieces[index].identity;
            let whole = Partial::whole(identity, counted.hand_over());
            self.parts().insert(index, whole.clone());
            // For a process that is killed before the key comes. Without this
            // line the piece is brought again then, and no more.
            let _ = self.list(index, whole, disk).await;
        }
    }

    fn list_failed(&self, error: io::Error) -> Failure {
        let path = self.folder.join(parts::FILE_NAME);
        Failure::Stop(StreamError::io(&path, error))
    }

    /// The result of `work`, unless the fetch ends first.
    async fn until_halt<T>(&self, work: impl Future<Output = T>) -> Result<T, Failure> {
        tokio::select! {
            biased;
            () = self.halt.cancelled() => Err(Failure::Stop(StreamError::Cancelled)),
            done = work => Ok(done),
        }
    }

    /// Accounts for bytes that arrived, and waits until they are let through.
    ///
    /// # Errors
    ///
    /// When the fetch ends first. They are accounted for all the same.
    async fn pay(&self, bytes: usize) -> Result<(), Failure> {
        tokio::select! {
            // Polled first, for that is what accounts for them.
            biased;
            () = self.options.consume(bytes as u64) => Ok(()),
            () = self.halt.cancelled() => Err(Failure::Stop(StreamError::Cancelled)),
        }
    }
}

/// How many workers a job needs. Those whose piece waits for its key bring
/// nothing meanwhile, so there are as many again if pieces have one. More are
/// not worth it: what is all there and can't be read piles up on the disk, for a
/// key that may never come.
fn workers(start: &Start, parallel: usize) -> usize {
    let places = parallel.max(1);
    let has_keys = || {
        let mut todo = start.todo.iter();
        todo.any(|index| start.pieces[*index].key.is_some())
    };
    let most = match start.todo.len() > places && has_keys() {
        true => places.saturating_mul(2),
        false => places,
    };
    most.min(start.todo.len())
}

/// Ends the fetch when a worker panics: the others would wait for its piece.
struct AtWork<'a>(&'a Job);

impl Drop for AtWork<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.halt.cancel();
        }
    }
}

/// One worker: takes the next piece nobody has taken until none is left. It
/// gives one back whose server wants to be left alone, and then rests for as
/// long as others get something from there.
pub(crate) async fn work(job: Arc<Job>, events: mpsc::UnboundedSender<Event>, disk: Disk) {
    let _at_work = AtWork(&job);
    let served = Served::default();
    loop {
        let taken = job.queue.take(&job.pieces, &served, &job.halt).await;
        let brought = match taken {
            Ok(Some(index)) => match fetch_piece(&job, index, &served, &events, &disk).await {
                // The queue knows who is left alone.
                Err(StreamError::RateLimited { wait: Some(_), .. }) => {
                    job.queue.put_back(index);
                    Ok(())
                }
                brought => brought,
            },
            Ok(None) => return,
            Err(error) => Err(error),
        };
        match brought {
            Ok(()) => {}
            // Asked to stop.
            Err(StreamError::Cancelled) => return,
            Err(error) => {
                job.halt.cancel();
                let _ = events.send(Event::Failed(error));
                return;
            }
        }
    }
}

/// Brings the piece at `index` to disk under its final name, trying again
/// as often as the options allow; a try that brought more of it than there was
/// does not count. The piece is announced on `events` the
/// moment it has its name.
async fn fetch_piece(
    job: &Arc<Job>,
    index: usize,
    served: &Served,
    events: &mpsc::UnboundedSender<Event>,
    disk: &Disk,
) -> Result<(), StreamError> {
    let id = job.pieces[index].id;
    let retries = Retries {
        most: job.options.piece_retries,
        delay: job.options.retry_delay,
        stop: &job.halt,
        crowd: &job.crowd,
    };
    let reached = || job.parts().get(&index).map_or(0, |part| part.bytes);
    let brought = with_retries(id, retries, reached, |turn| {
        try_piece(job, index, served, turn, events, disk)
    });
    match brought.await {
        Err(StreamError::Piece {
            cause: PieceError::Status(404),
            ..
        }) if job.last_may_be_missing && index + 1 == job.pieces.len() => {
            // What an earlier fetch had of it goes. If that fails, it is a file
            // too many, and nothing that speaks of it is left at the end.
            let _ = job.start_over(index, disk).await;
            let part = job.part_path(index);
            let _ = disk.run(move || blocking::remove_file(part)).await;
            let _ = events.send(Event::Missing { index });
            Ok(())
        }
        result => result,
    }
}

/// The right to ask for one piece and to receive it: one of the fetch's own
/// places, and of the connections it shares with others. The key of a piece is
/// waited for without either: other pieces can be brought meanwhile.
struct Place<'a> {
    _active: Active<'a>,
    _connection: Option<Taken>,
    _own: Option<SemaphorePermit<'a>>,
}

/// An answer that is fit to be written.
struct Answer {
    response: NetResponse,
    expected: Expected,
    /// The bytes of the piece that are on disk and that it goes on after.
    from: u64,
    /// What to note when it is broken off.
    part: Option<Partial>,
}

/// One try: the request, the body into the temporary file, the checks, the
/// rename.
async fn try_piece(
    job: &Arc<Job>,
    index: usize,
    served: &Served,
    mut turn: Option<Turn>,
    events: &mpsc::UnboundedSender<Event>,
    disk: &Disk,
) -> Result<(), Failure> {
    let path = job.part_path(index);
    let failed = |error: io::Error| Failure::Stop(StreamError::io(&path, error));

    let whole = job
        .parts()
        .get(&index)
        .filter(|part| part.is_whole())
        .cloned();
    if let Some(part) = whole {
        // It was stopped after its last byte, or its key did not come.
        let reopened = PartFile::reopen(path.clone(), part.bytes, disk).await;
        let file = reopened.map_err(failed)?;
        job.parts().remove(&index);
        let counted = Counted::resumed(&job.bytes, part.bytes);
        return finish(job, index, file, counted, turn, events, disk).await;
    }

    let place = job.place().await?;
    let answer = loop {
        let part = job.parts().get(&index).cloned();
        match ask(job, index, part, served).await? {
            Some(answer) => break answer,
            None => job.start_over(index, disk).await?,
        }
    };
    let Answer {
        mut response,
        expected,
        from,
        part,
    } = answer;
    job.crowd.served(turn.take());
    if let Some(exact) = expected.exact {
        job.sizes().settle(index, from + exact);
    }

    let (mut file, mut counted) = if from > 0 {
        let reopened = PartFile::reopen(path.clone(), from, disk).await;
        let file = reopened.map_err(failed)?;
        job.parts().remove(&index);
        (file, Counted::resumed(&job.bytes, from))
    } else {
        job.start_over(index, disk).await?;
        let created = PartFile::create(path.clone(), disk).await;
        (created.map_err(failed)?, Counted::new(&job.bytes))
    };
    let most = from.saturating_add(expected.most);
    let coming = Coming {
        index,
        part: part.as_ref(),
        most,
    };
    let received = receive(job, &mut response, &mut file, &mut counted, coming, disk).await;
    // The answer is read as far as it is wanted: the host slot is free for
    // the next piece while this one is finished on disk.
    drop(response);
    let received = received.and_then(|()| match expected.exact {
        // No piece of a stream is empty. An answer without a byte is a server
        // that had nothing to give this time, whatever its headers said.
        _ if counted.bytes == 0 => Err(Failure::Retry(PieceError::Empty)),
        Some(exact) if counted.bytes != from + exact => Err(Failure::Retry(PieceError::Short {
            expected: from + exact,
            received: counted.bytes,
        })),
        _ => Ok(()),
    });
    if let Err(failure) = received {
        // It may ask again, but not as one that is served.
        served.set(None);
        let is_cut = matches!(
            failure,
            Failure::Retry(_) | Failure::Stop(StreamError::Cancelled)
        );
        // Stopped between the last byte and the end of the answer.
        let is_whole = expected
            .exact
            .is_some_and(|exact| counted.bytes > 0 && counted.bytes == from + exact);
        let part = match is_whole {
            true => Some(Partial::whole(job.pieces[index].identity, counted.bytes)),
            false => part,
        };
        if is_cut
            && let Some(mut part) = part
            && counted.bytes > 0
            && file.keep().await.is_ok()
        {
            part.bytes = counted.hand_over();
            job.parts().insert(index, part);
        }
        return Err(failure);
    }
    drop(place);
    finish(job, index, file, counted, None, events, disk).await
}

/// Asks for a piece, or for what is missing of it when `part` of it is on
/// disk. `None` when that part is of no use: the file is another one by now, or
/// the server does not send parts any more. It has to be asked for as a whole
/// then, which is no new try.
async fn ask(
    job: &Job,
    index: usize,
    part: Option<Partial>,
    served: &Served,
) -> Result<Option<Answer>, Failure> {
    let piece = &job.pieces[index];
    // What is left to pay for the bytes of others is paid before more are
    // asked for.
    job.until_halt(job.options.consume(0)).await?;
    let rest = part.as_ref().map(|part| ByteRange {
        offset: piece.range.map_or(0, |range| range.offset) + part.bytes,
        length: part.total - part.bytes,
    });
    let mut request = job.sender.piece(&piece.url, rest.or(piece.range));
    if let Some(part) = &part {
        request = request.header(IF_RANGE, part.validator.as_str());
    }
    let slot = job.until_halt(job.sender.slot(&piece.url)).await?;
    let slot = slot.map_err(|error| refused(&job.sender, piece.id, error))?;
    // As late as can be: others may have been turned away while this worker
    // waited for its place, or for the slot.
    let may_ask = job.queue.may_ask(&piece.url, served);
    may_ask.map_err(Failure::Stop)?;
    let sent = slot.offer(job.sender.send(request));
    let response = match job.until_halt(sent).await? {
        Ok(response) => {
            served.set(Server::of(&piece.url));
            response
        }
        // 416: the file is shorter than it was.
        Err(NetError::Status { status, .. }) if part.is_some() && status.as_u16() == 416 => {
            return Ok(None);
        }
        Err(error) => {
            if let Some(wait) = job.sender.long_wait(&error) {
                let closed = job.queue.close(&piece.url, Refused::Piece, &error, wait);
                return Err(Failure::Stop(closed));
            }
            return Err(refused(&job.sender, piece.id, error));
        }
    };
    if piece.refuse_page && is_web_page(&response) {
        return Err(Failure::Final(PieceError::WebPage));
    }
    let most = job.options.limits.max_piece_bytes;
    let is_rest = response.status().as_u16() == 206;
    if let (Some(part), Some(rest), true) = (&part, rest, is_rest) {
        let expected = match expect(Some(rest), &response, most) {
            Ok(expected) => expected,
            Err(Failure::Retry(cause)) => return Err(Failure::Retry(cause)),
            Err(_) => return Ok(None),
        };
        let sizes = part.file.zip(expected.file);
        let is_same_size = sizes.is_some_and(|(ours, theirs)| ours == theirs);
        if sizes.is_some() && !is_same_size
            || !part.validator.is_borne_out_by(&response, is_same_size)
        {
            return Ok(None);
        }
        let known = Partial {
            file: part.file.or(expected.file),
            ..part.clone()
        };
        return Ok(Some(Answer {
            response,
            expected,
            from: part.bytes,
            part: Some(known),
        }));
    }
    let expected = match expect(piece.range, &response, most) {
        Ok(expected) => expected,
        // It sent the whole file, and only a part of that is the piece.
        Err(Failure::Final(PieceError::Range(_))) if part.is_some() => return Ok(None),
        Err(failure) => return Err(failure),
    };
    let part = Partial::begin(piece.identity, expected.exact, expected.file, &response);
    Ok(Some(Answer {
        response,
        expected,
        from: 0,
        part,
    }))
}

/// The piece that an answer brings.
struct Coming<'a> {
    index: usize,
    /// See [`Answer::part`].
    part: Option<&'a Partial>,
    /// The bytes it may have.
    most: u64,
}

/// Writes the body of an answer to `file`. Now and then what is there is synced
/// and put on the list, if the piece can be gone on with.
///
/// Nothing is counted or written before the speed limit has let it through,
/// with one exception: a fetch that is stopped keeps what it has received.
async fn receive(
    job: &Arc<Job>,
    response: &mut NetResponse,
    file: &mut PartFile,
    counted: &mut Counted<'_>,
    Coming { index, part, most }: Coming<'_>,
    disk: &Disk,
) -> Result<(), Failure> {
    let path = file.path().to_owned();
    let failed = |error: io::Error| Failure::Stop(StreamError::io(&path, error));
    let every = job.options.sync_every;
    let (mut synced, mut wait) = (Instant::now(), every);
    let receiving = job.crowd.receive();
    loop {
        let chunk = match job.until_halt(response.chunk()).await? {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return Ok(()),
            Err(error) => return Err(Failure::Retry(transport(error))),
        };
        receiving.add(chunk.len());
        // Checked before the chunk is written: the file never holds more
        // than the piece may have.
        if counted.bytes + chunk.len() as u64 > most {
            return Err(Failure::Final(PieceError::TooLarge { limit: most }));
        }
        let mut rest = &chunk[..];
        while !rest.is_empty() {
            let (now, later) = rest.split_at(rest.len().min(SLICE));
            // One that is stopped here keeps this much, and lets go of the
            // rest of what it was handed: that can be some hundred KiB, which
            // a slow limit has not let through for a long time.
            let paid = job.pay(now.len()).await;
            let total = counted.add(now.len() as u64);
            if let Some(limit) = job.options.limits.max_total_bytes
                && total > limit
            {
                return Err(Failure::Stop(StreamError::TooLarge { piece: None, limit }));
            }
            file.write(now).await.map_err(failed)?;
            paid?;
            rest = later;
            if let Some(part) = part
                && synced.elapsed() >= wait
            {
                let begun = Instant::now();
                file.sync().await.map_err(failed)?;
                let mut now = part.clone();
                now.bytes = counted.bytes;
                let listed = job.list(index, now, disk).await;
                listed.map_err(|error| job.list_failed(error))?;
                synced = Instant::now();
                wait = every.max((synced - begun).saturating_mul(SYNC_REST));
            }
        }
    }
}

/// Decrypts a piece that is all there, if it has to be, and gives it its
/// name. Up to the moment in which its bytes begin to change, a failure or a
/// stop leaves all of it for another try. `turn` is for a key that was turned
/// away.
async fn finish(
    job: &Arc<Job>,
    index: usize,
    mut file: PartFile,
    counted: Counted<'_>,
    turn: Option<Turn>,
    events: &mpsc::UnboundedSender<Event>,
    disk: &Disk,
) -> Result<(), Failure> {
    let piece = &job.pieces[index];
    let path = file.path().to_owned();
    let failed = |error: io::Error| Failure::Stop(StreamError::io(&path, error));
    // On disk before the piece gets its final name: a name the state file
    // lists never stands for bytes that were still on their way.
    file.close().await.map_err(failed)?;

    let mut size = counted.bytes;
    if let (Some(key), Some(decryptor)) = (&piece.key, &job.options.decryptor) {
        let encrypted = EncryptedPiece {
            piece: piece.id,
            path: &path,
            key_uri: &key.uri,
            iv: key.iv,
            sequence: key.sequence,
        };
        let prepared = job.until_halt(decryptor.prepare(encrypted.clone())).await;
        if let Err(failure) = prepared
            .and_then(|done| done.map_err(|error| not_decrypted(job, &key.uri, &path, error)))
        {
            job.keep_whole(index, file, counted, disk).await;
            return Err(failure);
        }
        job.crowd.served(turn);
        // The file holds either kind of bytes once the decryptor has begun.
        let taken_back = job.take_back(index, disk).await;
        taken_back.map_err(|error| job.list_failed(error))?;
        let mut has_begun = false;
        let decrypted = job.until_halt(async {
            has_begun = true;
            decryptor.decrypt(encrypted).await
        });
        let decrypted = decrypted.await;
        if !has_begun {
            job.keep_whole(index, file, counted, disk).await;
            return Err(Failure::Stop(StreamError::Cancelled));
        }
        decrypted?.map_err(|error| not_decrypted(job, &key.uri, &path, error))?;
        let there = tokio::fs::metadata(file.path()).await;
        size = there.map_err(failed)?.len();
    }

    // The rename, the count and the announcement are one step on the
    // blocking pool: a fetch that is dropped right here still learns of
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

/// A key that did not come for a reason that may pass is asked for again. A
/// disk that did not take the plain bytes of the piece at `path` is a fault of
/// the disk, as it is when the piece itself is written.
///
/// A key server that wants to be left alone is, by all workers.
fn not_decrypted(
    job: &Job,
    key_uri: &Url,
    path: &Path,
    error: Box<dyn Error + Send + Sync>,
) -> Failure {
    match error.downcast::<Aes128Error>().map(|error| *error) {
        Ok(Aes128Error::Io { source, .. }) => {
            let source = Arc::try_unwrap(source)
                .unwrap_or_else(|shared| io::Error::new(shared.kind(), shared));
            Failure::Stop(StreamError::io(path, source))
        }
        Ok(Aes128Error::KeyLimited { wait, answer }) => match wait {
            Some(wait) => Failure::Stop(job.queue.close(key_uri, Refused::Key, &answer, wait)),
            None => Failure::Busy(server_only(&answer)),
        },
        Ok(error) if error.may_pass() => Failure::Retry(PieceError::Decrypt(error.into())),
        Ok(error) => Failure::Final(PieceError::Decrypt(error.into())),
        Err(error) => Failure::Final(PieceError::Decrypt(error)),
    }
}

/// One more piece that is being brought, for as long as this lives.
struct Active<'a>(&'a AtomicUsize);

impl<'a> Active<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The bytes of one piece, counted into the fetch's total as they arrive and
/// taken out again if they are lost.
struct Counted<'a> {
    total: &'a AtomicU64,
    bytes: u64,
    kept: bool,
}

impl<'a> Counted<'a> {
    fn new(total: &'a AtomicU64) -> Self {
        Self::resumed(total, 0)
    }

    /// Goes on after `bytes` that are in the total already.
    fn resumed(total: &'a AtomicU64, bytes: u64) -> Self {
        Self {
            total,
            bytes,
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

/// The size of the file at `path`, if there is a file. Blocks.
pub(crate) fn file_size(path: &std::path::Path) -> Option<u64> {
    let metadata = blocking::metadata(path).ok()?;
    metadata.is_file().then_some(metadata.len())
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

        // The beginning was there and is counted once. All of it goes when
        // the try is lost.
        let mut more = Counted::resumed(&total, 304);
        assert_eq!(more.add(6), 1310);
        drop(more);
        assert_eq!(total.load(Ordering::SeqCst), 1000);
    }
}
