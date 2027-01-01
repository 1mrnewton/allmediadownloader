use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_net::{
    HopCookies, HostLimiter, HostPermit, LimitNotes, Limiting, Net, NetError, NetResponse,
    RequestBuilder, SendOptions, StatusCode, Url, header, shown,
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::watch,
    task::{JoinHandle, JoinSet},
};
use tracing::{debug, info, warn};

use crate::{
    EngineError, Packing, ProbeInfo, Progress, RangeProgress, RateLimiter, RateShare, Segment,
    SegmentTable, Source, SourceRequest,
    error::{PartFileGone, nameless},
    file::{PartFile, create_beside},
    limits::{Limits, long_wait},
    marks::{Found, KnownBy, Marks},
    packed::Encoding,
    probe::{self, Target, content_range_len, content_range_start, content_range_total},
    room,
    segments::SegmentIdx,
    synced::Synced,
    traffic::{Doubt, MAX_REPEATS, Refusal, Refused, Traffic, Unanswered},
    watch::Watch,
};

/// Tuning for one download.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Most connections to open for this file.
    pub connections: usize,
    /// Smallest range worth its own connection. Below this, splitting costs
    /// more (TCP/TLS setup) than it gains.
    pub min_split: u64,
    /// Bytes buffered per connection before each disk write.
    pub write_buffer: usize,
    /// Speed limit for this download alone (on top of the engine-wide one,
    /// of which every download gets an even part).
    pub limit: RateLimiter,
    /// Failures in a row a connection tolerates before the download fails.
    /// A failure after new bytes arrived starts the count again, so a link
    /// that keeps breaking but keeps delivering is retried for as long as it
    /// takes.
    pub max_retries: u32,
    /// Wait before the first retry. It doubles with every further failure in
    /// a row, up to 32 times this.
    pub retry_delay: Duration,
    /// Where partial data goes. Defaults to `<dest>.part`. A file that is
    /// here already is taken for this download's own, from an earlier run or
    /// from [`reserve`](crate::reserve), and written over. Unless there is a
    /// [`DownloadRequest::resume`] and it says that the file is another one:
    /// that one stays as it is, and the download starts over in a new one
    /// beside it, which its next [`ResumeState`] names. A file that another
    /// download is writing to at the moment is left alone too, and this one
    /// ends with [`EngineError::PartialInUse`].
    pub part_path: Option<PathBuf>,
    /// What happens when something is at [`DownloadRequest::dest`] by the
    /// time the download is complete. Off (the default): it stays as it is,
    /// and the download is saved under the next free name, which
    /// [`Outcome::Completed`] tells. On: a file there is replaced, in one
    /// step and only by the complete download.
    pub replace: bool,
    /// Has the last word on the complete file, before it gets its name and
    /// replaces anything.
    pub check: Option<FileCheck>,
    /// How often the partial file is synced to the disk while the download
    /// runs. Only what was synced is in
    /// [`resume_state`](DownloadControl::resume_state), so this is about what
    /// a crash, a power cut or a disk that is pulled out costs. A disk that
    /// fills up costs as much: it can refuse in a sync what it took before,
    /// and nothing tells what of it. On a disk that takes long over it, it
    /// is done less often, about every ten seconds.
    ///
    /// Each time the download also looks whether its partial file is still
    /// there, and ends if it isn't
    /// ([`EngineError::is_partial_file_gone`]). It does that from a server
    /// without ranges too, where nothing is synced before the end.
    pub sync_every: Duration,
}

/// Looks at a complete file that is still under its partial name, and says
/// what is wrong with it if it is not to be kept
/// ([`EngineError::Rejected`]). It runs where it may block.
#[derive(Clone)]
pub struct FileCheck(Arc<Look>);

type Look = dyn Fn(&Path) -> Result<(), String> + Send + Sync;

impl FileCheck {
    pub fn new(look: impl Fn(&Path) -> Result<(), String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(look))
    }

    pub(crate) fn look(&self, file: &Path) -> Result<(), String> {
        (self.0)(file)
    }
}

impl fmt::Debug for FileCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FileCheck")
    }
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            connections: 8,
            min_split: 1024 * 1024,
            write_buffer: 256 * 1024,
            limit: RateLimiter::unlimited(),
            max_retries: 5,
            retry_delay: Duration::from_millis(500),
            part_path: None,
            replace: false,
            check: None,
            sync_every: Duration::from_secs(2),
        }
    }
}

/// Everything needed to continue a paused download later, even after the app
/// restarts. Store it however you like (it's `Serialize`); pass it back in
/// [`DownloadRequest::resume`].
///
/// It describes bytes in the partial file, so it is only used if that file
/// is still there with those bytes in it ([`is_in`](Self::is_in)) and the
/// server still has the same file. Otherwise the download starts over.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeState {
    pub total: u64,
    /// Validators from the original probe. If the server reports different
    /// ones on resume, the file changed and the download starts over.
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// The server sends another ETag with every reply, so `etag` is `None`
    /// and says nothing. The file is then known by its size and date alone,
    /// and without a date the download starts over.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub etag_varies: bool,
    pub segments: Vec<Segment>,
    /// The bytes are as the server sent them. A state from a version that
    /// asked for a file a server packs unasked in another way doesn't say
    /// so, and then such a file starts over: some of its bytes may be
    /// unpacked and others not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_sent: bool,
    /// What the partial file is known by. Not in a state from a version that
    /// went by its length alone.
    #[serde(default, skip_serializing_if = "Marks::is_empty")]
    pub marks: Marks,
    /// The name of the partial file, if it isn't the one that was asked for
    /// because another file is there. It is in the same folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<String>,
}

impl ResumeState {
    pub fn downloaded(&self) -> u64 {
        self.segments.iter().map(|s| s.downloaded).sum()
    }

    /// Whether the file at `part` is the partial file that this state is
    /// about: it has the full length, and what it holds is what was written
    /// there. A copy that was put back is as good as the file itself. Another
    /// file of the same length is not, and neither is this one if somebody
    /// has written to it. That is checked in some places all over the file
    /// and not everywhere. If the state has no bytes, the file has none
    /// either, only the room for them. So a file that was written to, on a disk
    /// that went before the first sync, is not known again. Whoever is sure
    /// that nobody else uses the path starts over in it without a state, and
    /// saves the room for a second file.
    ///
    /// A state from an older version knows only the length. Reads a few
    /// megabytes at most, and blocks for that long.
    pub fn is_in(&self, part: &Path) -> io::Result<bool> {
        Ok(self.known_by().look(part, self.total)? == Found::Own)
    }

    fn known_by(&self) -> KnownBy<'_> {
        if !self.marks.is_empty() {
            KnownBy::Marks(&self.marks)
        } else if self.as_sent && self.downloaded() == 0 {
            KnownBy::NoData
        } else {
            KnownBy::Length
        }
    }

    /// The path of the partial file, if `asked` is where it should be:
    /// [`DownloadRequest::part_path`].
    pub fn part_path(&self, asked: &Path) -> PathBuf {
        let name = self.partial.as_deref().map(Path::new);
        // Never out of the folder, whatever somebody has put there.
        match name.filter(|name| name.file_name() == Some(name.as_os_str())) {
            Some(name) => asked.with_file_name(name),
            None => asked.to_owned(),
        }
    }

    /// Same file on the server as when this state was saved, and the same
    /// bytes of it?
    pub(crate) fn matches(&self, info: &ProbeInfo) -> bool {
        self.is_same_file(info) && (self.as_sent || info.encoding.is_none())
    }

    fn is_same_file(&self, info: &ProbeInfo) -> bool {
        if self.etag_varies {
            let dated = self.last_modified.is_some();
            return info.total == Some(self.total)
                && dated
                && self.last_modified == info.last_modified;
        }
        let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => a == b,
            _ => true, // a server that never sent one can't contradict us
        };
        info.total == Some(self.total)
            && same(&self.etag, &info.etag)
            && same(&self.last_modified, &info.last_modified)
    }
}

/// How a download ended, when it didn't fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Completed {
        /// Where the file is. Not always [`DownloadRequest::dest`]: if
        /// something was there by the end of the download, this is
        /// `name (1).ext`, `name (2).ext`, and so on. And if the server
        /// sent the file packed although nobody asked for that, the name
        /// says so: `name.ext.gz` ([`ProbeInfo::packed`]).
        path: PathBuf,
        bytes: u64,
    },
    /// Stopped by [`DownloadHandle::pause`]. `None` means the next attempt
    /// starts from zero: the server doesn't support ranges, or the pause came
    /// before anything was known about the file. A pause that early returns
    /// the state the download was to resume from, if it was given one. Always
    /// `None` after [`DownloadHandle::cancel`].
    Paused(Option<ResumeState>),
}

/// One download to start.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub source: Arc<dyn Source>,
    /// Final path. The file is written to the part path and renamed when
    /// complete. If anything is here by then (a file, a folder, a link,
    /// also a broken one), it is left alone and the download gets the next
    /// free name, `name (1).ext` and so on, unless
    /// [`DownloadOptions::replace`] is set. A file the server has packed
    /// ([`ProbeInfo::packed`]) gets `.gz` or the like at the end of the name
    /// if it isn't there. [`Outcome::Completed`] says where the file is.
    ///
    /// A process killed in the instant in which the file gets its name can
    /// leave an empty file under it. The partial file is complete then, and
    /// resuming the download saves it under the next free name.
    pub dest: PathBuf,
    pub options: DownloadOptions,
    pub resume: Option<ResumeState>,
    /// Skip the probe if you already ran [`Engine::probe`] for this source.
    pub probe: Option<ProbeInfo>,
}

impl DownloadRequest {
    pub fn new(source: Arc<dyn Source>, dest: impl Into<PathBuf>) -> Self {
        Self {
            source,
            dest: dest.into(),
            options: DownloadOptions::default(),
            resume: None,
            probe: None,
        }
    }

    /// Where the partial file is, unless something else is there: then
    /// [`ResumeState::part_path`] has its name.
    pub fn part_path(&self) -> PathBuf {
        self.options.part_path.clone().unwrap_or_else(|| {
            let mut p = self.dest.clone().into_os_string();
            p.push(".part");
            p.into()
        })
    }
}

/// The accelerator. Cheap to clone; clones share the connection pool and the
/// engine-wide speed limit.
#[derive(Debug, Clone)]
pub struct Engine {
    pub(crate) net: Net,
    global_limit: RateLimiter,
}

impl Engine {
    pub fn new(net: Net) -> Self {
        Self {
            net,
            global_limit: RateLimiter::unlimited(),
        }
    }

    /// Speed limit shared by every download of this engine. Change it live
    /// with [`RateLimiter::set_rate`].
    ///
    /// It is divided evenly between the downloads that are running: one on
    /// a single connection gets as much as one on eight, and what a
    /// download doesn't use goes to the others. Together they stay on the
    /// limit.
    pub fn global_limit(&self) -> &RateLimiter {
        &self.global_limit
    }

    /// Size, range support and filename, without downloading the file.
    ///
    /// If the server refuses with a 403 it is asked again after 0.5, 1 and 2
    /// seconds, because it may allow one connection only and still count the
    /// last one. So a link that is really dead takes 3.5 seconds. A 429 or
    /// 503 is repeated by [`Net`] as its [`RetryPolicy`] says: by default
    /// with the same waits, or those the server asks for in `Retry-After`, up
    /// to 30 seconds each. One that asks for more is not asked again:
    /// [`EngineError::RateLimited`]. Drop the future to stop waiting.
    ///
    /// [`RetryPolicy`]: allmedia_net::RetryPolicy
    pub async fn probe(&self, source: &dyn Source) -> Result<ProbeInfo, EngineError> {
        let req = source.request().await?;
        let probed = probe::probe(&self.net, &req, &LimitNotes::new()).await;
        probed.map_err(|e| e.into_ending(&self.net))
    }

    /// Starts a download in the background. Needs a tokio runtime.
    pub fn start(&self, request: DownloadRequest) -> DownloadHandle {
        let (stop_tx, _) = watch::channel(Signal::Run);
        let shared = Arc::new(Shared {
            table: Mutex::new(None),
            meta: Mutex::new(None),
            downloaded: AtomicU64::new(0),
            total: AtomicU64::new(UNKNOWN),
            traffic: Traffic::default(),
            limits: Limits::default(),
            signal: stop_tx,
            claimable: watch::Sender::new(true),
            marks: Mutex::default(),
            synced: Synced::default(),
        });
        let (engine, of_run) = (self.clone(), shared.clone());
        let task = tokio::spawn(async move {
            let net = engine.net.clone();
            let ended = run(engine, request, of_run).await;
            ended.map_err(|e| e.into_ending(&net))
        });
        DownloadHandle { shared, task }
    }
}

/// Control and status for a running download.
#[derive(Debug)]
pub struct DownloadHandle {
    shared: Arc<Shared>,
    task: JoinHandle<Result<Outcome, EngineError>>,
}

impl DownloadHandle {
    /// A cloneable remote for this download: progress, pause and resume
    /// state, usable while another task awaits [`DownloadHandle::wait`].
    pub fn control(&self) -> DownloadControl {
        DownloadControl {
            shared: self.shared.clone(),
        }
    }

    pub fn progress(&self) -> Progress {
        self.control().progress()
    }

    /// See [`DownloadControl::resume_state`].
    pub fn resume_state(&self) -> Option<ResumeState> {
        self.shared.resume_state()
    }

    /// See [`DownloadControl::pause`].
    pub fn pause(&self) {
        self.control().pause();
    }

    /// See [`DownloadControl::cancel`].
    pub fn cancel(&self) {
        self.control().cancel();
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Waits for the download to finish, pause or fail.
    pub async fn wait(self) -> Result<Outcome, EngineError> {
        self.task
            .await
            .map_err(|e| EngineError::Io(io::Error::other(e)))?
    }
}

/// Progress and pause for a running download, without owning it.
#[derive(Debug, Clone)]
pub struct DownloadControl {
    shared: Arc<Shared>,
}

impl DownloadControl {
    pub fn progress(&self) -> Progress {
        let total = self.shared.total.load(Ordering::Relaxed);
        Progress {
            downloaded: self.shared.downloaded.load(Ordering::Relaxed),
            total: (total != UNKNOWN).then_some(total),
            connections: self.shared.traffic.receiving(),
        }
    }

    /// The server that has turned the download away and is asked again in a
    /// moment, if that is all it waits for: no connection receives anything.
    pub fn limited(&self) -> Option<Limiting> {
        let limits = &self.shared.limits;
        let is_receiving = self.shared.traffic.receiving() > 0;
        limits.notes.now().filter(|_| !is_receiving)
    }

    /// The current resume state, for saving periodically while the download
    /// runs (so a crash loses at most a few seconds). `None` until the probe
    /// is done, or if the server doesn't support ranges.
    ///
    /// It holds what is on the disk itself, which can be a little less than
    /// [`progress`](Self::progress) counts
    /// ([`DownloadOptions::sync_every`]). When the download has stopped it
    /// has everything, unless the disk went away, failed or was full: then
    /// it has what the last sync that worked has brought there.
    ///
    /// A disk that is only slow costs nothing. If the last sync isn't done a
    /// few seconds after the download was told to stop, the state has
    /// everything that was written, for those who can't wait any longer
    /// ([`awaits_disk`](Self::awaits_disk)). Should that sync fail after
    /// all, the state has what was synced before.
    pub fn resume_state(&self) -> Option<ResumeState> {
        self.shared.resume_state()
    }

    /// The byte ranges of the file, how far each is, and where data is coming
    /// in. In the order in which they were made, not by their place in the
    /// file. `None` when there is no [`resume_state`](Self::resume_state).
    ///
    /// They count what was written, also what is not in the resume state yet.
    /// What they hold together can be a little ahead of what
    /// [`progress`](Self::progress) counts at the same moment.
    pub fn ranges(&self) -> Option<Vec<RangeProgress>> {
        self.shared.table().as_ref().map(SegmentTable::ranges)
    }

    /// The download was told to stop, and only a slow disk keeps it from
    /// ending. [`resume_state`](Self::resume_state) has everything that was
    /// written by now. A program that has to quit can do so: the system goes
    /// on bringing it to the disk.
    pub fn awaits_disk(&self) -> bool {
        self.shared.synced.is_trusted()
    }

    /// Asks every connection to stop after flushing what it has. The download
    /// then ends with [`Outcome::Paused`], as soon as the disk has taken
    /// everything. A disk that takes longer than a minute is not waited for.
    pub fn pause(&self) {
        self.shared.tell(Signal::Pause);
    }

    /// Stops the download, and nothing of it has to be kept: for one that is
    /// removed. Also ends the wait of one that was paused and still has to
    /// save something.
    ///
    /// The download then ends with [`Outcome::Paused`]`(None)` without waiting
    /// for the disk. It starts no last sync, doesn't write what it has
    /// received, and closes its partial file. What is at
    /// [`DownloadOptions::part_path`] stays there, with anything in it, and is
    /// the caller's to delete. A partial file that the download had to make
    /// beside that one it deletes itself, once it has begun to write there. One
    /// that an earlier run has made ([`ResumeState::partial`]) can still be
    /// there after a cancel that came before that.
    ///
    /// One thing can't be called back: what the system is in the middle of, be
    /// it a write, a sync, or a look at the file as the download begins. It has
    /// the file open until it is done, which on a disk on the network can keep
    /// the folder from being deleted.
    ///
    /// The file is locked for that long too. So a new download at the same path
    /// can end with [`EngineError::PartialInUse`] for a moment after this one
    /// has ended, and on a slow disk for longer. Begin it at another path, or
    /// try again a little later. A [`pause`](Self::pause) gives the lock back
    /// before it ends.
    ///
    /// Of what a download does with the disk as it begins, only making the
    /// partial file is waited for: made later, it could bring back a folder
    /// that is deleted by then.
    ///
    /// If the download was complete and just getting its name, it ends with
    /// [`Outcome::Completed`] all the same.
    pub fn cancel(&self) {
        self.shared.tell(Signal::Cancel);
    }
}

const UNKNOWN: u64 = u64::MAX;

/// After a sync the disk is left alone for so many times as long as that
/// took: other writes to the file may have to wait for it.
const SYNC_REST: u32 = 10;

/// But for no longer than this, unless [`DownloadOptions::sync_every`] says
/// so. What comes in meanwhile is lost if a slow disk is pulled out.
const LONGEST_REST: Duration = Duration::from_secs(10);

/// How long a disk has to delete a file that nobody needs any more, until the
/// download ends without knowing.
const CLEAN_UP: Duration = Duration::from_secs(1);

/// How long a disk has for the last sync of a download that was told to stop
/// until it counts as slow ([`patience`]).
const SLOW: Duration = Duration::from_secs(3);

/// How many times [`SLOW`] a download waits for that sync.
const PATIENCE: u32 = 20;

/// A connection writes what it has received at least this often, however
/// little it is. Progress counts written bytes: under a speed limit a
/// connection can take seconds to fill its write buffer, and a download
/// would look stalled and then jump.
const FLUSH_EVERY: Duration = Duration::from_millis(250);

/// What arrives is passed through the speed limits in pieces of this size.
/// The HTTP layer hands over up to 400 KiB at once when the server is faster
/// than the limit. Taken as one, that would count when the last byte of it is
/// earned: seconds without progress under a low limit, and then a jump.
const PIECE: usize = 16 * 1024;

/// How often a connection that is waiting (for its next chunk, or for the
/// speed limit) looks whether another download on its host waits for its
/// share, and whether it holds bytes that should be written. One that is not
/// waiting looks after every chunk.
const YIELD_CHECK: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Run,
    Pause,
    /// Another connection failed for good. The rest write out what they
    /// already hold (it stays resumable) and stop; the download ends with
    /// that connection's error.
    Abort,
    /// Nothing has to be kept. Nobody waits for the disk any more, and no
    /// other signal comes after this one.
    Cancel,
}

/// What identifies the file being downloaded: its size and the validators
/// the server sent with it.
#[derive(Debug, Clone)]
struct FileMeta {
    total: u64,
    /// `None` also if it turned out to be [`EtagTrust::Useless`].
    etag: Option<String>,
    last_modified: Option<String>,
    trust: EtagTrust,
    /// See [`ProbeInfo::encoding`].
    encoding: Option<Encoding>,
    /// See [`ResumeState::partial`].
    partial: Option<String>,
}

/// How far another ETag proves that the file is another one.
///
/// Most servers send one ETag for one file. Some make up a new one for every
/// reply, and there it proves nothing. The two are told apart by the first
/// answers of a download. As soon as one repeats the known ETag, the server
/// is of the first kind for good.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EtagTrust {
    /// Only one answer has named the ETag so far. `other` is one that a
    /// later answer named instead.
    New { other: Option<String> },
    /// Two answers agreed on it, or there are bytes of the file it names
    /// from before a pause. Another one means another file.
    Proven,
    /// The server sends another one with every reply.
    Useless,
}

/// What [`FileMeta::compare`] finds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Compared {
    /// Nothing says that it is another file.
    Same,
    /// The server has another file now; the text says what differs.
    Changed(String),
    /// Another ETag, and it can't be told yet whether that means anything.
    /// The next answer decides: if it has the other ETag again, the file
    /// changed, which the text says.
    Unsure(String),
}

/// The validators of one response, for [`FileMeta::compare`].
#[derive(Debug, Default, Clone, Copy)]
struct Seen<'a> {
    total: Option<u64>,
    etag: Option<&'a str>,
    last_modified: Option<&'a str>,
    /// The response's `Date`, to recognise a `Last-Modified` that is just
    /// the time of the answer.
    date: Option<&'a str>,
}

impl FileMeta {
    /// The file as the probe saw it. With `resumed`, there are bytes of it
    /// from before a pause: a validator the server didn't repeat this time
    /// is kept, for the checks below and for the next pause.
    fn new(total: u64, info: &ProbeInfo, resumed: Option<&ResumeState>) -> Self {
        let saved =
            |pick: fn(&ResumeState) -> &Option<String>| resumed.and_then(|r| pick(r).clone());
        let last_modified = info
            .last_modified
            .clone()
            .or_else(|| saved(|r| &r.last_modified));
        let etag = info.etag.clone().or_else(|| saved(|r| &r.etag));
        let (etag, trust) = match resumed {
            Some(r) if r.etag_varies => (None, EtagTrust::Useless),
            Some(r) if r.etag.is_some() => (etag, EtagTrust::Proven),
            _ => (etag, EtagTrust::New { other: None }),
        };
        Self {
            total,
            etag,
            last_modified,
            trust,
            encoding: info.encoding.clone(),
            partial: None,
        }
    }

    /// Compares a range response with the file this download started with,
    /// and learns from it what the server's ETags are worth. Only what both
    /// sides sent is compared: a missing header proves nothing.
    fn compare(&mut self, seen: Seen<'_>) -> Compared {
        if let Some(total) = seen.total
            && total != self.total
        {
            return Compared::Changed(format!(
                "its size was {} bytes and is now {total}",
                self.total
            ));
        }
        if let (Some(ours), Some(theirs)) = (self.etag.as_deref(), seen.etag) {
            // The ETag is the better validator: when it's there it decides,
            // and the date isn't looked at (mirrors of one file often
            // agree on the ETag but not on the date).
            if same_etag(ours, theirs) {
                self.trust = EtagTrust::Proven;
                return Compared::Same;
            }
            let what = format!("its ETag was {ours} and is now {theirs}");
            let EtagTrust::New { other } = &mut self.trust else {
                return Compared::Changed(what);
            };
            match self.last_modified.as_deref() {
                // A date from before this answer that stayed the same: it is
                // the ETag that means nothing.
                Some(date) if seen.last_modified == Some(date) && seen.date != Some(date) => {}
                _ => match other {
                    // Three answers, three ETags.
                    Some(other) if !same_etag(other, theirs) => {}
                    _ => {
                        *other = Some(theirs.to_owned());
                        return Compared::Unsure(what);
                    }
                },
            }
            info!("server sends another ETag with every reply; going by size and date");
            self.etag = None;
            self.trust = EtagTrust::Useless;
        }
        if let (Some(ours), Some(theirs)) = (self.last_modified.as_deref(), seen.last_modified)
            && ours != theirs
            // Some servers stamp every answer with the current time. Such a
            // date says nothing about the file, so it can't condemn it.
            && seen.date != Some(theirs)
        {
            return Compared::Changed(format!(
                "it was last modified {ours} and is now dated {theirs}"
            ));
        }
        Compared::Same
    }
}

/// The ETag, if it may be sent as `If-Range`: that header needs a strong
/// validator, so a weak ETag (`W/"..."`) doesn't qualify. Neither does
/// `Last-Modified`: with one-second resolution it only counts as strong
/// under conditions a client can't check.
fn strong_etag(tag: &str) -> Option<&str> {
    (tag.len() >= 2 && tag.starts_with('"') && tag.ends_with('"')).then_some(tag)
}

/// Two ETags name the same content. The weakness prefix is ignored (HTTP's
/// "weak comparison"), because servers add it for reasons that don't change
/// the bytes we get: we always ask for the uncompressed file.
fn same_etag(a: &str, b: &str) -> bool {
    let opaque = |tag: &'_ str| -> String { tag.trim().trim_start_matches("W/").to_owned() };
    opaque(a) == opaque(b)
}

#[derive(Debug)]
struct Shared {
    table: Mutex<Option<SegmentTable>>,
    /// The file as the probe saw it, and what range responses have shown
    /// about it since. Each of them is checked against this.
    meta: Mutex<Option<FileMeta>>,
    /// Bytes written to disk.
    downloaded: AtomicU64,
    total: AtomicU64,
    traffic: Traffic,
    limits: Limits,
    signal: watch::Sender<Signal>,
    /// Whether the table has a range another connection could take
    /// ([`SegmentTable::claimable`]), kept current by [`Shared::with_table`].
    /// A connection that waits for a host slot watches it: when the last
    /// such range is gone there is nothing left to wait for.
    claimable: watch::Sender<bool>,
    /// The marks of what the table says is written. Only used while the
    /// table is locked, so that the two agree.
    marks: Mutex<Marks>,
    /// What of the table is on the disk.
    synced: Synced,
}

impl Shared {
    fn table(&self) -> MutexGuard<'_, Option<SegmentTable>> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with_table<R>(&self, f: impl FnOnce(&mut SegmentTable) -> R) -> R {
        let mut guard = self.table();
        let table = guard
            .as_mut()
            .expect("segment table is set before workers start");
        let result = f(table);
        // Still under the table's lock, so the two never disagree.
        let claimable = table.claimable();
        self.claimable
            .send_if_modified(|was| std::mem::replace(was, claimable) != claimable);
        result
    }

    fn marks(&self) -> MutexGuard<'_, Marks> {
        self.marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What was written so far, whether the disk has it or not.
    fn written(&self) -> Option<(Vec<Segment>, Marks)> {
        let table = self.table();
        let segments = table.as_ref()?.segments();
        Some((segments, self.marks().clone()))
    }

    fn resume_state(&self) -> Option<ResumeState> {
        let meta = self.meta.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let FileMeta {
            total,
            etag,
            last_modified,
            trust,
            encoding: _,
            partial,
        } = meta?;
        // Set together with the table.
        let written = self.written()?;
        let (segments, marks) = match self.synced.is_trusted() {
            true => written,
            false => self.synced.known(),
        };
        Some(ResumeState {
            total,
            etag,
            last_modified,
            etag_varies: trust == EtagTrust::Useless,
            segments,
            as_sent: true,
            marks,
            partial,
        })
    }

    /// Whether an answer comes from the file this download started with
    /// ([`check_partial`]).
    fn check(
        &self,
        answer: &Answer<'_>,
        expected_start: u64,
        sent_if_range: bool,
    ) -> Result<(), FetchError> {
        let mut meta = self.meta.lock().unwrap_or_else(|e| e.into_inner());
        let meta = meta
            .as_mut()
            .expect("the file is known before workers start");
        check_partial(answer, expected_start, meta, sent_if_range)
    }

    fn signal(&self) -> Signal {
        *self.signal.borrow()
    }

    /// Has every connection stop, unless they were told to do so for good.
    fn tell(&self, to: Signal) {
        self.signal.send_if_modified(|signal| {
            let is_open = *signal != Signal::Cancel;
            if is_open {
                *signal = to;
            }
            is_open
        });
    }

    /// Has every connection stop, if nobody has told them to yet.
    fn abort(&self) {
        self.signal.send_if_modified(|signal| {
            let runs = *signal == Signal::Run;
            if runs {
                *signal = Signal::Abort;
            }
            runs
        });
    }

    fn is_cancelled(&self) -> bool {
        self.signal() == Signal::Cancel
    }

    /// Resolves once nothing of the download has to be kept.
    async fn cancelled(&self) {
        let mut signal = self.signal.subscribe();
        // An error can't come: this has the sender.
        let _ = signal.wait_for(|signal| *signal == Signal::Cancel).await;
    }

    /// What `work` gives, or `None` as soon as nothing of the download has to
    /// be kept. For questions to a disk, which may never answer. The disk goes
    /// on with what it was asked, so that must not make a file: the caller may
    /// have deleted the folder by then.
    async fn unless_cancelled<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.cancelled() => None,
            done = work => Some(done),
        }
    }
}

/// One download's place on the host it fetches from. A host's connection
/// slots are shared evenly between the downloads that have a seat there
/// (see [`HostLimiter`]): each gets a connection at once, and gives up what
/// it holds beyond its share when another one waits. Dropping the seat
/// leaves the host.
#[derive(Debug)]
struct Seat {
    limiter: HostLimiter,
    url: Url,
    party: u64,
}

impl Seat {
    fn take(net: &Net, url: &Url) -> Result<Self, EngineError> {
        let limiter = net.limiter().clone();
        let party = limiter.join(url)?;
        Ok(Self {
            limiter,
            url: url.clone(),
            party,
        })
    }

    /// Waits for a connection slot. The permit goes to the request with
    /// [`HostPermit::offer`].
    async fn connection(&self) -> Result<HostPermit, EngineError> {
        Ok(self.limiter.acquire_for(&self.url, self.party).await?)
    }

    /// Whether to give one connection up now, for another download on this
    /// host. `true` stands for exactly one connection, which the caller
    /// must then close.
    fn should_yield(&self) -> bool {
        self.limiter.should_yield(&self.url, self.party)
    }

    /// Whether `url` is on the host this seat is for.
    fn is_at(&self, url: &Url) -> bool {
        self.url.host_str() == url.host_str()
            && self.url.port_or_known_default() == url.port_or_known_default()
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.limiter.leave(&self.url, self.party);
    }
}

/// A connection slot, with the seat it was given to. A slot is for one
/// host: after a fresh link moved the download elsewhere, one from the old
/// host is of no use for a request to the new one.
struct Slot {
    seat: Arc<Seat>,
    permit: HostPermit,
}

async fn run(
    engine: Engine,
    request: DownloadRequest,
    shared: Arc<Shared>,
) -> Result<Outcome, EngineError> {
    let look = async {
        let req = request.source.request().await?;
        let info = match request.probe.clone() {
            Some(info) => info,
            None => probe::probe(&engine.net, &req, &shared.limits.notes).await?,
        };
        Ok::<_, EngineError>((req, info))
    };
    let mut signal = shared.signal.subscribe();
    let (req, info) = tokio::select! {
        biased;
        // Nothing was done yet: what there was to resume is still there.
        _ = stopped(&mut signal) => {
            let resume = request.resume.filter(|_| !shared.is_cancelled());
            return Ok(Outcome::Paused(resume));
        }
        found = look => found?,
    };
    if let Some(total) = info.total {
        shared.total.store(total, Ordering::Relaxed);
    }
    info!(
        url = %shown(&info.url),
        total = info.total,
        ranges = info.ranges,
        "download starting"
    );

    let Some(mut partial) = Partial::find(&request, &info, &shared).await? else {
        return Ok(Outcome::Paused(None));
    };
    let path = partial.path.clone();
    let is_beside = partial.beside().is_some();
    let mut held = partial.file.take();
    let ended = if info.segmentable() {
        run_segmented(&engine, &request, req, &info, partial, &shared, &mut held).await
    } else {
        run_single(&engine, &request, req, &info, &path, &shared, &mut held).await
    };
    if shared.is_cancelled() && !matches!(ended, Ok(Outcome::Completed { .. })) {
        // Nobody but this download knows a path beside the one it was given,
        // so nobody else could delete the file. Only one that is open can be
        // told from another one at its path. It is not unlocked: a write can
        // still be under way, and the lock goes when that is done.
        if let Some(file) = held.filter(|_| is_beside) {
            let delete = tokio::task::spawn_blocking(move || file.delete());
            let _ = tokio::time::timeout(CLEAN_UP, delete).await;
        }
        return Ok(Outcome::Paused(None));
    }
    if let Some(file) = held {
        // It is empty if there is nothing to go on with.
        if is_beside {
            let delete = file.blocking(PartFile::delete_if_empty);
            if tokio::time::timeout(CLEAN_UP, delete).await.is_err() {
                // Still locked, so that nobody begins to write to it before
                // the disk has got that far.
                return ended;
            }
        }
        file.unlock().await;
    }
    ended
}

/// Where a download writes to, and what is there of it already.
struct Partial {
    /// What [`DownloadRequest::part_path`] says.
    asked: PathBuf,
    path: PathBuf,
    /// The state that `path` has the bytes of, if the download goes on with
    /// them.
    resumed: Option<ResumeState>,
    /// The file at `path`, locked, if it was opened to look at those bytes, or
    /// made. So nobody has changed them since.
    file: Option<PartFile>,
}

impl Partial {
    /// Looks whether the partial file is what the request's state says. If
    /// it is another file, there is a new one beside it from here on. If
    /// another download is writing to it, that is an error. `None`: cancelled.
    async fn find(
        request: &DownloadRequest,
        info: &ProbeInfo,
        shared: &Shared,
    ) -> Result<Option<Self>, EngineError> {
        let asked = request.part_path();
        let Some(state) = request.resume.clone() else {
            return Ok(Some(Self {
                path: asked.clone(),
                asked,
                resumed: None,
                file: None,
            }));
        };
        let path = state.part_path(&asked);
        let look = {
            let (state, path) = (state.clone(), path.clone());
            move || {
                let file = PartFile::open_existing(&path)?;
                let known_by = state.known_by();
                let found = match &file {
                    Some(file) => known_by.look_into(file.contents(), state.total)?,
                    // It isn't there, or can only be read.
                    None => known_by.look(&path, state.total)?,
                };
                Ok::<_, EngineError>((file, found))
            }
        };
        // This reads some megabytes.
        let looked = shared.unless_cancelled(tokio::task::spawn_blocking(look));
        let Some(looked) = looked.await else {
            return Ok(None);
        };
        let (file, found) = looked.map_err(io::Error::other)??;
        let resumed = match found {
            Found::Own if state.matches(info) => Some(state),
            Found::Own => {
                info!("file changed on the server since the pause; starting over");
                None
            }
            Found::Nothing | Found::Spoilt => {
                warn!(
                    path = %path.display(),
                    "partial file is missing or was cut short; starting over"
                );
                None
            }
            Found::Anothers => {
                let from = asked.clone();
                let create = tokio::task::spawn_blocking(move || create_beside(&from));
                let new = create.await.map_err(io::Error::other)??;
                warn!(
                    path = %path.display(),
                    new = %new.path().display(),
                    "partial file is another one or was changed; leaving it alone and starting over"
                );
                return Ok(Some(Self {
                    asked,
                    path: new.path().to_owned(),
                    resumed: None,
                    // The one before is of no concern to this download.
                    file: Some(new),
                }));
            }
        };
        Ok(Some(Self {
            asked,
            path,
            resumed,
            file,
        }))
    }

    /// See [`ResumeState::partial`].
    fn beside(&self) -> Option<String> {
        let is_beside = self.path != self.asked;
        let name = self.path.file_name().filter(|_| is_beside)?;
        Some(name.to_string_lossy().into_owned())
    }
}

// ---------------------------------------------------------------------------
// Segmented (multi-connection) downloads
// ---------------------------------------------------------------------------

/// Opens and locks the partial file at `path`, or makes it. So this is waited
/// for also by a download that is cancelled.
async fn open_part_file(path: &Path) -> Result<PartFile, EngineError> {
    let path = path.to_owned();
    let opened = tokio::task::spawn_blocking(move || PartFile::open(&path)).await;
    opened.map_err(io::Error::other)?
}

/// Whether something is at `path`, also a link that leads nowhere.
async fn is_there(path: &Path) -> bool {
    let path = path.to_owned();
    let look = move || std::fs::symlink_metadata(path).is_ok();
    tokio::task::spawn_blocking(look).await.unwrap_or(false)
}

/// State shared by the connections of one segmented download.
struct Ctx {
    engine: Engine,
    source: Arc<dyn Source>,
    current: tokio::sync::Mutex<Current>,
    /// Whether the source is being asked for a fresh link ([`refresh`]).
    /// Until it is there, nobody has a use for a slot on the old link's
    /// host, and asking for the link may need one itself. So connections
    /// that hold or wait for a slot watch this and let go of it. Afterwards
    /// they wait where the download is then: a fresh link can be on another
    /// host.
    refreshing: watch::Sender<bool>,
    /// The generation of the link in use, for [`Workers`].
    generation: watch::Sender<u64>,
    file: PartFile,
    shared: Arc<Shared>,
    options: DownloadOptions,
    /// This download's part of the engine-wide speed limit.
    global: RateShare,
    /// The size of the file.
    total: u64,
    /// Whether ranges are fetched at the same time, so that each needs a
    /// connection of its own ([`SendOptions::file_part`]). Not for a file
    /// that is too small to be split: it can use the connection that is open
    /// from the probe.
    side_by_side: bool,
}

/// The request connections use now. `generation` goes up on each refresh,
/// so several connections hitting the same expired link refresh it once.
struct Current {
    req: SourceRequest,
    url: Url,
    /// See [`ProbeInfo::left_origin`].
    left_origin: bool,
    /// See [`ProbeInfo::cookies`].
    cookies: HopCookies,
    generation: u64,
    refreshes: u32,
    /// The `If-Range` value of range requests: the strong ETag this run's
    /// probe returned, if it returned one. Never a tag saved at an earlier
    /// pause: the server asked now may have no ETag for the file (a fresh
    /// link can lead to another host), and it answers a tag it can't
    /// confirm with the whole file. For the same reason it is dropped when
    /// a server answers it that way in mid-download ([`FetchError::Unconfirmed`]).
    if_range: Option<String>,
    /// The download's place on the host of `url`.
    seat: Arc<Seat>,
}

const MAX_REFRESHES: u32 = 3;

enum SegmentEnd {
    /// This segment has nothing left (finished, or its end moved by a steal).
    Done,
    /// Paused or aborted. Or there was nothing to do but to send a request,
    /// and the server wants none ([`Limits::is_closed`]).
    Stopped,
    /// The server refused another connection (429, 503, or 403 for the link
    /// the others use) while others are still downloading. This connection
    /// steps aside for as long as the link lasts; the rest carry on and take
    /// over its range. Or it wants to be left alone for longer than can be sat
    /// out, and this connection asks no more, whether there are others or not.
    Yield {
        /// The link that was refused.
        generation: u64,
    },
    /// No answer came, and other connections are at work or try the same. This
    /// one leaves the range to them and rests ([`Traffic::rested`]).
    Rest,
    /// The connection was given to another download on the same host, which
    /// was waiting for its share. The range stays claimable; this
    /// connection comes back when the host has a slot for it again.
    Shared,
}

#[derive(Debug)]
enum FetchError {
    /// The server says that the link is no good any more (401, 410).
    Expired { generation: u64 },
    /// The server answered 403: an expired link, or one connection too many.
    Refused(Refused),
    /// The server answered `If-Range` with the whole file, but nothing it
    /// said about that file differs from ours: it has no ETag for it, or it
    /// doesn't compare. Not a changed file; ask again without `If-Range`.
    Unconfirmed,
    /// The answer has another ETag than the first one, and nothing shows yet
    /// whether the file changed or the server sends another one every time.
    /// Asking again tells ([`Compared::Unsure`]).
    AnotherEtag(String),
    Other {
        error: EngineError,
        /// Nothing of a body arrived, and no status said why: the connection
        /// was refused, broke off or stayed silent.
        unanswered: bool,
    },
}

impl From<EngineError> for FetchError {
    fn from(e: EngineError) -> Self {
        Self::Other {
            error: e,
            unanswered: false,
        }
    }
}

async fn run_segmented(
    engine: &Engine,
    request: &DownloadRequest,
    req: SourceRequest,
    info: &ProbeInfo,
    partial: Partial,
    shared: &Arc<Shared>,
    // The partial file, for as long as it has to be locked.
    held: &mut Option<PartFile>,
) -> Result<Outcome, EngineError> {
    let total = info.total.expect("segmentable implies a known size");
    let opts = &request.options;

    let part_path = &partial.path;
    let resumed = partial.resumed.as_ref();
    let table = match resumed {
        Some(r) => SegmentTable::from_segments(&r.segments, opts.min_split),
        None => SegmentTable::plan(total, opts.connections, opts.min_split),
    };
    let missing = total.saturating_sub(table.downloaded());
    let look = async {
        room::check(part_path.clone(), total, missing).await?;
        Ok::<_, EngineError>(is_there(part_path).await)
    };
    // One that is there already was reserved for this download, or is its
    // own from an earlier run.
    let Some(reserved) = shared.unless_cancelled(look).await else {
        return Ok(Outcome::Paused(None));
    };
    let reserved = reserved?;
    let file = match held {
        Some(file) => file.clone(),
        // Or it is there and couldn't be opened to look at it. Then the error
        // says why.
        None => held.insert(open_part_file(part_path).await?).clone(),
    };
    let is_new = resumed.is_none();
    let make_room = file.blocking(move |file| {
        if is_new {
            file.clear()?;
        }
        file.set_len(total)
    });
    let Some(has_room) = shared.unless_cancelled(make_room).await else {
        return Ok(Outcome::Paused(None));
    };
    if let Err(e) = has_room {
        // A disk without sparse files can turn out to be full here.
        let e = room::write_error(e, part_path, missing);
        if is_new {
            discard(shared, held, reserved);
        }
        return Err(e);
    }

    shared
        .downloaded
        .store(table.downloaded(), Ordering::Relaxed);
    let marks = resumed.map(|r| r.marks.clone()).unwrap_or_default();
    *shared.marks() = marks.clone();
    shared.synced.begin(table.segments(), marks);
    *shared.table() = Some(table);
    let meta = FileMeta {
        partial: partial.beside(),
        ..FileMeta::new(total, info, resumed)
    };
    let etag_varies = meta.trust == EtagTrust::Useless;
    *shared.meta.lock().unwrap_or_else(|e| e.into_inner()) = Some(meta);

    shared.limits.ask(&info.url);
    let ctx = Arc::new(Ctx {
        engine: engine.clone(),
        source: request.source.clone(),
        current: tokio::sync::Mutex::new(Current {
            req,
            url: info.url.clone(),
            left_origin: info.left_origin,
            cookies: info.cookies.clone(),
            generation: 0,
            refreshes: 0,
            if_range: info
                .etag
                .as_deref()
                .filter(|_| !etag_varies)
                .and_then(strong_etag)
                .map(str::to_owned),
            seat: Arc::new(Seat::take(&engine.net, &info.url)?),
        }),
        refreshing: watch::Sender::new(false),
        generation: watch::Sender::new(0),
        file: file.clone(),
        shared: shared.clone(),
        options: opts.clone(),
        global: engine.global_limit.share(),
        total,
        side_by_side: opts.connections > 1 && missing / 2 >= opts.min_split,
    });

    let mut workers = Workers {
        ctx: ctx.clone(),
        running: JoinSet::new(),
        next_id: 0,
    };
    // By itself, so that it counts also while a connection waits to write.
    let mut waiting = JoinSet::new();
    waiting.spawn(patience(shared.clone(), Watch::new(&file, false)));
    let mut broken = None;
    let fetched = {
        let fetch = workers.fetch();
        tokio::pin!(fetch);
        loop {
            tokio::select! {
                fetched = &mut fetch => break fetched,
                e = keep_synced(shared, &file, opts.sync_every), if broken.is_none() => {
                    // What comes now would be lost too.
                    shared.abort();
                    broken = Some(e);
                }
            }
        }
    };
    drop(workers);
    drop(ctx);

    let disk_failed = |e| {
        let written = shared.downloaded.load(Ordering::Relaxed);
        room::write_error(e, part_path, total.saturating_sub(written))
    };
    // From here on the file is closed as soon as this returns, if no write or
    // sync is under way.
    if shared.is_cancelled() {
        return Ok(Outcome::Paused(None));
    }
    if !matches!(fetched, Ok(true)) {
        shared.abort();
        // Nobody writes any more. A process that quits now, or a next run,
        // doesn't have to wait for the last sync.
        file.unlock().await;
        if let Err(EngineError::Io(_) | EngineError::DiskFull { .. }) = fetched {
            shared.synced.distrust();
        }
        // This one has everything. If it fails, the state says less. A file
        // that is not there any more needs none.
        if !broken.as_ref().is_some_and(PartFileGone::is_in) {
            tokio::select! {
                biased;
                synced = sync(shared, &file) => if let Err(e) = synced {
                    warn!(path = %part_path.display(), "couldn't sync: {e}");
                },
                () = shared.cancelled() => {}
                _ = waiting.join_next() => {
                    warn!(path = %part_path.display(), "not waiting for the disk any longer");
                }
            }
        }
        fetched?;
        return match broken {
            Some(e) if shared.signal() != Signal::Pause => Err(disk_failed(e)),
            _ => Ok(Outcome::Paused(shared.resume_state())),
        };
    }
    tokio::select! {
        biased;
        synced = sync(shared, &file) => synced.map_err(disk_failed)?,
        () = shared.cancelled() => return Ok(Outcome::Paused(None)),
    }
    let path = finish(request, file, held, info.packed).await?;
    info!(path = %path.display(), bytes = total, "download complete");
    Ok(Outcome::Completed { path, bytes: total })
}

/// Has the disk take what was written to `file` so far, and notes it for the
/// resume state.
async fn sync(shared: &Arc<Shared>, file: &PartFile) -> io::Result<()> {
    let (shared, file) = (shared.clone(), file.downgrade());
    let written = |shared: &Shared| shared.written().unwrap_or_default();
    // Its turn may come only after another sync, and by then nobody may want
    // it any more.
    let sync = move || match file.upgrade() {
        Some(file) => file.sync(),
        None => Err(io::ErrorKind::Interrupted.into()),
    };
    let work = move || shared.synced.sync(|| written(&shared), sync);
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

/// Syncs the file now and then for as long as the download runs, until that
/// fails or the file isn't there any more.
async fn keep_synced(shared: &Arc<Shared>, file: &PartFile, every: Duration) -> io::Error {
    let mut watch = Watch::new(file, false);
    let mut wait = every;
    loop {
        tokio::time::sleep(wait).await;
        if watch.is_gone().await {
            return PartFileGone::error(file.path());
        }
        let began = Instant::now();
        if let Err(e) = sync(shared, file).await {
            return e;
        }
        wait = rest_after(began.elapsed(), every);
    }
}

/// How long to wait with the next sync when one `took` so long.
fn rest_after(took: Duration, every: Duration) -> Duration {
    every.max(took.saturating_mul(SYNC_REST).min(LONGEST_REST))
}

/// How long a download that was told to stop waits for the disk: this ends
/// when there is no use in it any more.
///
/// A disk that takes its time but has the partial file is slow, and what was
/// written to it counts. One that has gone has what was synced before. One
/// that doesn't answer may be either: some let nobody look at a file while it
/// is synced.
async fn patience(shared: Arc<Shared>, mut watch: Watch) {
    stopped(&mut shared.signal.subscribe()).await;
    for _ in 0..PATIENCE {
        tokio::time::sleep(SLOW).await;
        match watch.is_in_place().await {
            Some(Ok(true)) => shared.synced.trust(),
            Some(_) => return shared.synced.distrust(),
            None => {}
        }
    }
}

/// Gives the complete `file`, which is synced, its name, and returns that.
/// `held` has the file for as long as it has a use for it.
async fn finish(
    request: &DownloadRequest,
    file: PartFile,
    held: &mut Option<PartFile>,
    packed: Option<Packing>,
) -> Result<PathBuf, EngineError> {
    let part_path = file.path().to_owned();
    let (dest, replace) = saved_as(request, packed);
    if let Some(check) = request.options.check.clone() {
        file.check(check).await?;
    }
    // Not every system moves an open file.
    *held = None;
    let named = file.finish(dest, replace).await;
    named.map_err(|e| match e {
        // Also a new name takes a little space.
        EngineError::Io(e) => room::write_error(e, &part_path, 0),
        e => e,
    })
}

/// Where the file goes, and whether it may replace one there. If the server
/// packed it, that is a name that says so. What [`DownloadOptions::replace`]
/// allows is about the name that was asked for, and not about this one.
fn saved_as(request: &DownloadRequest, packed: Option<Packing>) -> (PathBuf, bool) {
    let dest = match packed {
        Some(packed) => packed.dest(&request.dest),
        None => request.dest.clone(),
    };
    let replace = request.options.replace && dest == request.dest;
    (dest, replace)
}

/// The connections of a download.
struct Workers {
    ctx: Arc<Ctx>,
    running: JoinSet<Result<Left, EngineError>>,
    /// No two workers ever have the same number: a range belongs to one, and
    /// so does the right to ask while the others wait.
    next_id: usize,
}

/// A worker has stopped, and nothing failed.
struct Left {
    /// The link it had to do with last.
    generation: u64,
}

impl Workers {
    /// Downloads until every byte is there (`true`), or the download is
    /// stopped.
    async fn fetch(&mut self) -> Result<bool, EngineError> {
        let shared = self.ctx.shared.clone();
        let mut connections = self.ctx.options.connections.max(1);
        loop {
            self.run(connections).await?;
            if shared.with_table(|t| t.is_complete()) {
                return Ok(true);
            }
            if shared.signal() != Signal::Run {
                return Ok(false);
            }
            // All have left because the server wants no more requests. The ones
            // that got data were the last.
            if let Some(e) = shared.limits.end() {
                return Err(e);
            }
            // Nobody paused, no connection failed, and bytes are missing: the
            // last connection found nothing to claim and left in the very
            // moment in which another one stepped aside for it (the server
            // wanted fewer) and had not let go of its range yet. One goes on.
            // It has nobody to step aside for, so it finishes or fails.
            debug!("no connection left before the last byte; going on with one");
            connections = 1;
        }
    }

    fn spawn(&mut self) {
        self.running.spawn(worker(self.ctx.clone(), self.next_id));
        self.next_id += 1;
    }

    /// Starts so many workers and returns when all have stopped. The first
    /// error is the download's.
    ///
    /// Workers leave when the server wants fewer connections. When there is
    /// a fresh link all of them come back: a link that expired while old
    /// connections still delivered looked like such a server, and a server
    /// that really is one says it again.
    async fn run(&mut self, connections: usize) -> Result<(), EngineError> {
        let all = self.ctx.options.connections.max(1);
        let mut fresh = self.ctx.generation.subscribe();
        for _ in 0..connections {
            self.spawn();
        }
        let mut failed = None;
        loop {
            let left = tokio::select! {
                Ok(()) = fresh.changed() => {
                    for _ in self.running.len()..all {
                        self.spawn();
                    }
                    continue;
                }
                left = self.running.join_next() => match left {
                    Some(left) => left,
                    None => return failed.map_or(Ok(()), Err),
                },
            };
            match left.unwrap_or_else(|e| Err(EngineError::Io(io::Error::other(e)))) {
                // It was still counted as running when the fresh link came.
                Ok(left) if left.generation < *self.ctx.generation.borrow() => self.spawn(),
                Ok(_) => {}
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
    }
}

/// Hands over what a worker has to itself when it stops, however it does.
struct LetGo<'a>(&'a Traffic, usize);

impl Drop for LetGo<'_> {
    fn drop(&mut self) {
        self.0.let_go(self.1);
    }
}

async fn worker(ctx: Arc<Ctx>, id: usize) -> Result<Left, EngineError> {
    let _let_go = LetGo(&ctx.shared.traffic, id);
    let left = || {
        Ok(Left {
            generation: *ctx.generation.borrow(),
        })
    };
    let mut signal = ctx.shared.signal.subscribe();
    let mut claimable = ctx.shared.claimable.subscribe();
    let mut resting = false;
    // Whether the server still gives this one something: it goes on with the
    // next range also if the server wants no others.
    let mut is_served = false;
    loop {
        if ctx.shared.signal() != Signal::Run {
            return left();
        }
        if !is_served && ctx.shared.limits.is_closed() {
            return left();
        }
        // A connection is asked for only when there is a range to use it
        // on: a download that waits for a slot makes the others on its host
        // give one up.
        if !ctx.shared.with_table(|t| t.claimable()) {
            return left(); // nothing left worth taking
        }
        if resting {
            // Without a slot and without a range.
            tokio::select! {
                biased;
                _ = stopped(&mut signal) => continue,
                _ = nothing_to_claim(&mut claimable) => continue,
                _ = ctx.shared.limits.closed() => continue,
                _ = ctx.shared.traffic.rested(id) => resting = false,
            }
        }
        // The slot comes before the range: while this connection waits for
        // its turn on the host, the others can still take every range.
        let slot = tokio::select! {
            biased;
            // The others took the last range while this one waited (or
            // finished the file). It leaves the queue now: the download
            // must not wait for a slot it has no use for, and nobody
            // should give a connection up for it.
            _ = nothing_to_claim(&mut claimable) => continue,
            slot = connection(&ctx, id, is_served, &mut signal) => slot,
        };
        let slot = match slot {
            Ok(Some(slot)) => slot,
            Ok(None) => return left(), // paused, aborted or not wanted
            Err(e) => {
                ctx.shared.tell(Signal::Abort);
                return Err(e);
            }
        };
        let Some(idx) = ctx.shared.with_table(|t| t.claim(id)) else {
            return left(); // the others took it meanwhile
        };
        let result = drive_segment(&ctx, id, idx, slot, &mut is_served).await;
        ctx.shared.with_table(|t| t.release(idx));
        ctx.shared.traffic.let_go(id);
        match result {
            Ok(SegmentEnd::Done) => {}
            Ok(SegmentEnd::Stopped) => return left(),
            Ok(SegmentEnd::Rest) => {
                debug!(worker = id, "no answer beside other connections; resting");
                resting = true;
            }
            Ok(SegmentEnd::Shared) => {
                debug!(
                    worker = id,
                    "gave a connection to another download on this host"
                );
            }
            Ok(SegmentEnd::Yield { generation }) => {
                info!(
                    worker = id,
                    "server limits connections; continuing with fewer"
                );
                return Ok(Left { generation });
            }
            Err(e) => {
                ctx.shared.tell(Signal::Abort);
                return Err(e);
            }
        }
    }
}

/// Waits until `worker` may send a request ([`Traffic::turn`]), and then for a
/// connection slot on the host the download fetches from. When a fresh link
/// is asked for meanwhile, it leaves that host's queue, and waits again on
/// the host of the new link. `None`: paused or aborted, or the server wants no
/// more requests and this worker [`is_served`](worker) no longer.
async fn connection(
    ctx: &Ctx,
    worker: usize,
    is_served: bool,
    signal: &mut watch::Receiver<Signal>,
) -> Result<Option<Slot>, EngineError> {
    let mut refreshing = ctx.refreshing.subscribe();
    loop {
        // Before the slot, not with it in hand: the one whose turn it is may
        // need it.
        tokio::select! {
            biased;
            _ = stopped(signal) => return Ok(None),
            _ = ctx.shared.limits.closed(), if !is_served => return Ok(None),
            _ = ctx.shared.traffic.turn(worker) => {}
        }
        // Marked as seen before the seat is read: a refresh that starts
        // after this point ends the wait below, even if it is over by then.
        refreshing.borrow_and_update();
        // A refresh holds the lock while it asks the source for a link,
        // which can take a while. A pause doesn't sit that out.
        let seat = tokio::select! {
            biased;
            _ = stopped(signal) => return Ok(None),
            current = ctx.current.lock() => current.seat.clone(),
        };
        tokio::select! {
            biased;
            _ = stopped(signal) => return Ok(None),
            _ = ctx.shared.limits.closed(), if !is_served => return Ok(None),
            _ = changed(&mut refreshing) => {}
            permit = seat.connection() => {
                let permit = permit?;
                return Ok(Some(Slot { seat, permit }));
            }
        }
    }
}

/// Downloads one segment to the end, retrying transient failures and
/// refreshing an expired link. `slot` is the host slot for the first
/// request; a retry waits for one of its own.
async fn drive_segment(
    ctx: &Ctx,
    worker: usize,
    idx: SegmentIdx,
    slot: Slot,
    is_served: &mut bool,
) -> Result<SegmentEnd, EngineError> {
    let mut slot = Some(slot);
    let cursor = || ctx.shared.with_table(|t| t.segment(idx).cursor());
    // Failures in a row. A failure after the segment moved forward is a
    // first failure again: a link that breaks every few hundred kilobytes
    // still gets the whole file, however long it is.
    let mut failures = 0;
    let mut cursor_at_failure = cursor();
    let mut signal = ctx.shared.signal.subscribe();
    let mut asked_about_etag = false;
    // Whether the HTTP layer may repeat a request that gets no answer. It
    // keeps its slot and its range for that time, which is right when there is
    // nobody else. Before that is known, the first failure is wanted at once.
    let mut patient = !ctx.side_by_side;
    loop {
        let generation = *ctx.generation.borrow();
        let fetched = fetch_segment(ctx, worker, idx, slot.take(), patient, is_served).await;
        if let Err(FetchError::Refused(_) | FetchError::Other { .. }) = fetched {
            *is_served = false;
        }
        let expired = match fetched {
            Ok(end) => return Ok(end),
            Err(FetchError::Expired { generation }) => generation,
            Err(FetchError::Refused(refused)) => {
                // Can wait for the answers to other requests. A pause
                // doesn't sit that out.
                let refusal = tokio::select! {
                    biased;
                    _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                    refusal = ctx.shared.traffic.judge(refused) => refusal,
                };
                let Refused { generation, .. } = refused;
                let repeats = match refusal {
                    Refusal::Cap => return Ok(SegmentEnd::Yield { generation }),
                    Refusal::Doubtful { repeats } => repeats,
                };
                match ctx.shared.traffic.doubt(worker, generation, repeats) {
                    Doubt::Repeat(n) => {
                        debug!(segment = idx, n, "refused with nobody else at work");
                        let wait = retry_wait(ctx.options.retry_delay, n);
                        if wait_or_stop(&ctx.shared, wait).await {
                            return Ok(SegmentEnd::Stopped);
                        }
                        continue;
                    }
                    // The next request waits for its turn.
                    Doubt::Wait => continue,
                    Doubt::Over => generation,
                }
            }
            // Can't loop: the next request goes out without `If-Range`, and
            // only an answer to that header ends here.
            Err(FetchError::Unconfirmed) => {
                info!("server can't confirm the ETag; range requests go on without If-Range");
                if without_if_range(ctx, &mut signal).await {
                    return Ok(SegmentEnd::Stopped);
                }
                continue;
            }
            // Not again: two answers with the other ETag are what a changed
            // file looks like.
            Err(FetchError::AnotherEtag(what)) if asked_about_etag => {
                return Err(EngineError::file_changed(what));
            }
            Err(FetchError::AnotherEtag(_)) => {
                asked_about_etag = true;
                if without_if_range(ctx, &mut signal).await {
                    return Ok(SegmentEnd::Stopped);
                }
                continue;
            }
            Err(FetchError::Other {
                error: e,
                unanswered,
            }) if e.is_transient() => {
                if unanswered {
                    let wait = |times| retry_wait(ctx.options.retry_delay, times);
                    let next = tokio::select! {
                        biased;
                        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                        next = ctx.shared.traffic.unanswered(worker, wait) => next,
                    };
                    if next == Unanswered::Rest {
                        return Ok(SegmentEnd::Rest);
                    }
                    if !patient {
                        // Not one of the failures that are counted: each of
                        // those is several for the HTTP layer. And a short
                        // wait, because the server may only have to notice
                        // that our last connection is closed.
                        patient = true;
                        debug!(segment = idx, error = %e, "no answer, and nobody else at work");
                        if wait_or_stop(&ctx.shared, wait(1) / 8).await {
                            return Ok(SegmentEnd::Stopped);
                        }
                        continue;
                    }
                }
                // If the server caps connections per client, use fewer
                // instead of failing. Only when another connection is making
                // progress; otherwise this is the only way forward, so retry.
                let mut wait = Duration::ZERO;
                if e.is_overloaded() {
                    let others = tokio::select! {
                        biased;
                        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                        others = ctx.shared.traffic.others_receive() => others,
                    };
                    if others {
                        return Ok(SegmentEnd::Yield { generation });
                    }
                    // One goes on asking for all of them.
                    let rest = |times| retry_wait(ctx.options.retry_delay, times);
                    let next = tokio::select! {
                        biased;
                        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                        next = ctx.shared.traffic.unanswered(worker, rest) => next,
                    };
                    if next == Unanswered::Rest {
                        return Ok(SegmentEnd::Rest);
                    }
                    let downloaded = ctx.shared.downloaded.load(Ordering::Relaxed);
                    if ctx.shared.limits.is_over(downloaded) {
                        return Err(e);
                    }
                    wait = asked_wait(&e);
                }
                let now = cursor();
                if now > cursor_at_failure {
                    failures = 0;
                    patient = !ctx.side_by_side;
                }
                cursor_at_failure = now;
                if failures >= ctx.options.max_retries {
                    return Err(e);
                }
                failures += 1;
                let wait = wait.max(retry_wait(ctx.options.retry_delay, failures));
                warn!(segment = idx, error = %e, failures, "connection failed, retrying");
                if wait_or_stop(&ctx.shared, wait).await {
                    return Ok(SegmentEnd::Stopped);
                }
                continue;
            }
            Err(FetchError::Other { error, .. }) => return Err(error),
        };
        // Asking the source can take a while. A pause ends it.
        tokio::select! {
            biased;
            _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
            refreshed = refresh(ctx, worker, expired) => refreshed?,
        }
    }
}

/// Leaves `If-Range` out of the requests from now on. Returns `true` if the
/// download was stopped first: another connection can hold the lock for as
/// long as the source takes to find a fresh link.
async fn without_if_range(ctx: &Ctx, signal: &mut watch::Receiver<Signal>) -> bool {
    tokio::select! {
        biased;
        _ = stopped(signal) => true,
        mut current = ctx.current.lock() => {
            current.if_range = None;
            false
        }
    }
}

/// How long to wait before retry number `failures` (1 = the first): the
/// base delay, doubled for each further failure in a row, at most 32 times.
fn retry_wait(base: Duration, failures: u32) -> Duration {
    base * 2u32.pow(failures.clamp(1, 6) - 1)
}

/// The wait a server has asked for that turned a request away. One that is too
/// long to sit out doesn't get here.
fn asked_wait(e: &EngineError) -> Duration {
    match e {
        EngineError::Net(e) => e.retry_after().unwrap_or_default(),
        _ => Duration::ZERO,
    }
}

/// Resolves once the download is paused or aborted. Drops the watch guard
/// immediately so the future stays `Send`.
async fn stopped(rx: &mut watch::Receiver<Signal>) {
    let _ = rx.wait_for(|s| *s != Signal::Run).await.map(|_| ());
}

/// Resolves once the table has no range left that another connection could
/// take.
async fn nothing_to_claim(rx: &mut watch::Receiver<bool>) {
    if rx.wait_for(|claimable| !*claimable).await.is_err() {
        // The download is gone, and so is whoever would have waited.
        std::future::pending::<()>().await;
    }
}

/// Resolves when the watched value changes.
async fn changed<T>(rx: &mut watch::Receiver<T>) {
    if rx.changed().await.is_err() {
        // The download is gone, and so is whoever would have waited.
        std::future::pending::<()>().await;
    }
}

/// Resolves while the source is being asked for a fresh link.
async fn asking_for_a_link(rx: &mut watch::Receiver<bool>) {
    if rx.wait_for(|refreshing| *refreshing).await.is_err() {
        // The download is gone, and so is whoever would have waited.
        std::future::pending::<()>().await;
    }
}

/// Sleeps, but wakes early on pause/abort, and when the server wants no more
/// requests. Returns `true` if stopped.
async fn wait_or_stop(shared: &Shared, wait: Duration) -> bool {
    let mut rx = shared.signal.subscribe();
    tokio::select! {
        _ = tokio::time::sleep(wait) => false,
        _ = stopped(&mut rx) => true,
        _ = shared.limits.closed() => true,
    }
}

/// Says that the source is being asked for a link, for as long as it's alive.
struct RefreshGuard<'a>(&'a watch::Sender<bool>);

impl<'a> RefreshGuard<'a> {
    fn new(refreshing: &'a watch::Sender<bool>) -> Self {
        refreshing.send_replace(true);
        Self(refreshing)
    }
}

impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

async fn refresh(ctx: &Ctx, worker: usize, seen: u64) -> Result<(), EngineError> {
    let mut cur = ctx.current.lock().await;
    if cur.generation != seen {
        return Ok(()); // another connection already refreshed it
    }
    if cur.refreshes >= MAX_REFRESHES {
        return Err(EngineError::LinkExpired);
    }
    info!("download link expired; asking the source for a fresh one");
    // Dropped before the lock is: whoever gets the lock finds it over.
    let _refreshing = RefreshGuard::new(&ctx.refreshing);
    let fresh = ctx.source.refresh().await?;
    if !cur.seat.is_at(&fresh.url) {
        // The fresh link is on another host: the download moves there.
        cur.seat = Arc::new(Seat::take(&ctx.engine.net, &fresh.url)?);
    }
    cur.url = fresh.url.clone();
    ctx.shared.limits.ask(&fresh.url);
    cur.left_origin = false;
    cur.cookies = HopCookies::default();
    cur.req = fresh;
    cur.generation += 1;
    cur.refreshes += 1;
    // Before the lock is dropped, so nobody uses the new link out of turn.
    ctx.shared.traffic.refreshed(worker, cur.generation);
    ctx.generation.send_replace(cur.generation);
    Ok(())
}

async fn send(
    net: &Net,
    request: RequestBuilder,
    options: &SendOptions,
) -> Result<NetResponse, NetError> {
    net.send_with(request.build()?, options).await
}

async fn fetch_segment(
    ctx: &Ctx,
    worker: usize,
    idx: SegmentIdx,
    mut slot: Option<Slot>,
    // Whether the HTTP layer repeats the request if no answer comes.
    patient: bool,
    // See [`worker`].
    is_served: &mut bool,
) -> Result<SegmentEnd, FetchError> {
    if ctx.shared.with_table(|t| t.segment(idx).is_done()) {
        return Ok(SegmentEnd::Done);
    }
    let mut signal = ctx.shared.signal.subscribe();
    let mut refreshing = ctx.refreshing.subscribe();
    let mut check = tokio::time::interval(YIELD_CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The link and a slot on its host, as one: the slot has to be from the
    // seat that belongs to the link the request goes to. A slot that was
    // waited for on a host the download has left since (a refresh can come
    // between the grant and here) is given back, and the wait starts again
    // where the download is now. Otherwise the request would take a slot
    // of the new host that isn't counted as this download's.
    let (req, (url, left_origin, cookies), generation, if_range, mut connection, slot) = loop {
        // From here to the end of the round the slot is held; a round that
        // doesn't end in a request gives it back.
        let held = match slot.take() {
            Some(held) => held,
            None => match connection(ctx, worker, *is_served, &mut signal).await? {
                Some(slot) => slot,
                None => return Ok(SegmentEnd::Stopped),
            },
        };
        // A connection given up while its bytes waited for the speed limit
        // left them unearned. The next one doesn't fetch more on top of
        // that: with downloads taking turns the limit would not hold.
        let earned = async { tokio::join!(ctx.global.consume(0), ctx.options.limit.consume(0)) };
        tokio::pin!(earned);
        loop {
            tokio::select! {
                biased;
                _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                _ = &mut earned => break,
                // See below.
                _ = asking_for_a_link(&mut refreshing) => break,
                _ = check.tick() => {
                    if held.seat.should_yield() {
                        return Ok(SegmentEnd::Shared);
                    }
                }
            }
        }
        let cur = tokio::select! {
            biased;
            _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
            cur = ctx.current.lock() => cur,
            // The lock is taken for as long as the source is asked for a
            // fresh link. The slot is not kept for that long: the source
            // may need one on this very host, and if this download held
            // them all, the two would wait for each other for ever.
            _ = asking_for_a_link(&mut refreshing) => continue,
        };
        if !Arc::ptr_eq(&held.seat, &cur.seat) {
            continue;
        }
        if !*is_served && ctx.shared.limits.is_closed() {
            return Ok(SegmentEnd::Stopped);
        }
        // Counted from here on. If it is another one's turn by now, the slot
        // is given back as well.
        if let Some(connection) = ctx.shared.traffic.ask(cur.generation, worker) {
            break (
                cur.req.clone(),
                (cur.url.clone(), cur.left_origin, cur.cookies.clone()),
                cur.generation,
                cur.if_range.clone(),
                connection,
                held,
            );
        }
    };
    let Slot { seat, permit } = slot;
    // Read after the wait: another connection may have taken the end of
    // this range meanwhile.
    let seg = ctx.shared.with_table(|t| t.segment(idx));
    if seg.is_done() {
        return Ok(SegmentEnd::Done);
    }

    let net = &ctx.engine.net;
    let range = seg.range_header();
    // `If-Range` tells the server which version we hold pieces of. If it has
    // another one it answers 200 with the whole file instead of a range from
    // the wrong file.
    let to = Target {
        url: &url,
        left_origin,
        cookies: &cookies,
    };
    let (mut builder, mut options) = probe::build(net, &req, to, Some(&range));
    if ctx.side_by_side {
        options = options.file_part();
    }
    if !patient {
        options = options.no_reconnect();
    }
    options = options.note_limits(&ctx.shared.limits.notes);
    if let Some(tag) = &if_range {
        builder = builder.header(header::IF_RANGE, tag);
    }
    // Connecting, TLS and the HTTP layer's own retries can take a while, so
    // pause must be able to interrupt them, not only the body transfer.
    let sent = tokio::select! {
        biased;
        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
        sent = permit.offer(send(net, builder, &options)) => sent,
    };
    let mut res = match sent {
        Ok(res) => res,
        Err(e) if e.status() == Some(StatusCode::FORBIDDEN) => {
            return Err(FetchError::Refused(connection.refused()));
        }
        Err(e) if e.is_link_expired() => return Err(FetchError::Expired { generation }),
        Err(e) => {
            if let Some(wait) = long_wait(net, &e) {
                info!(status = ?e.status(), ?wait, "server wants to be left alone for a while");
                ctx.shared.limits.close(&url, nameless(e), wait);
                return Ok(SegmentEnd::Yield { generation });
            }
            return Err(FetchError::Other {
                unanswered: e.status().is_none(),
                error: e.into(),
            });
        }
    };
    *is_served = true;
    // Before a single byte of the body is read: is this still our file?
    let answer = Answer::of(&res);
    ctx.shared
        .check(&answer, seg.cursor(), if_range.is_some())?;
    debug!(segment = idx, %range, "connection open");

    let mut buf = Vec::with_capacity(ctx.options.write_buffer);
    let mut flushed = Instant::now();
    // A connection is not given up before it has brought something: with a
    // server that takes longer to start than a turn lasts, downloads that
    // take turns would only ever open connections.
    let mut delivered = false;
    let mut receiving = None;
    'transfer: loop {
        let chunk = loop {
            tokio::select! {
                biased;
                _ = stopped(&mut signal) => {
                    flush(ctx, idx, &mut buf).await?;
                    return Ok(SegmentEnd::Stopped);
                }
                chunk = res.chunk() => break chunk,
                _ = check.tick(), if delivered => {
                    if seat.should_yield() {
                        break 'transfer;
                    }
                    if flushed.elapsed() >= FLUSH_EVERY {
                        if flush(ctx, idx, &mut buf).await? {
                            return Ok(SegmentEnd::Done);
                        }
                        flushed = Instant::now();
                    }
                }
            }
        };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(e) => {
                // The connection broke. What it delivered so far is good
                // data from a checked response: keep it, so the retry starts
                // after it and counts as progress.
                if flush(ctx, idx, &mut buf).await? {
                    return Ok(SegmentEnd::Done);
                }
                return Err(FetchError::Other {
                    error: e.into(),
                    unanswered: !delivered,
                });
            }
        };
        let Some(mut chunk) = chunk else {
            let reached_end = flush(ctx, idx, &mut buf).await?;
            if reached_end || ctx.shared.with_table(|t| t.segment(idx).is_done()) {
                return Ok(SegmentEnd::Done);
            }
            return Err(FetchError::Other {
                error: EngineError::protocol("connection closed before the range was complete"),
                unanswered: !delivered,
            });
        };

        // The bytes are here. What is left is to wait until the speed
        // limits allow them, and neither a pause nor another download has
        // to sit that out: everything received is kept and goes on the
        // books of both limits, so whatever comes next waits for it.
        delivered = true;
        connection.received();
        receiving.get_or_insert_with(|| Receiving::new(&ctx.shared, idx));
        let book = |bytes: usize| {
            ctx.global.book(bytes as u64);
            ctx.options.limit.book(bytes as u64);
        };
        while !chunk.is_empty() {
            let piece = chunk.split_to(chunk.len().min(PIECE));
            let n = piece.len() as u64;
            let limits =
                async { tokio::join!(ctx.global.consume(n), ctx.options.limit.consume(n)) };
            tokio::pin!(limits);
            loop {
                tokio::select! {
                    biased;
                    _ = stopped(&mut signal) => {
                        book(chunk.len());
                        buf.extend_from_slice(&piece);
                        buf.extend_from_slice(&chunk);
                        flush(ctx, idx, &mut buf).await?;
                        return Ok(SegmentEnd::Stopped);
                    }
                    _ = &mut limits => break,
                    _ = check.tick() => {
                        if seat.should_yield() {
                            book(chunk.len());
                            buf.extend_from_slice(&piece);
                            buf.extend_from_slice(&chunk);
                            break 'transfer;
                        }
                        // What was earned before doesn't wait with this
                        // piece.
                        if flushed.elapsed() >= FLUSH_EVERY {
                            if flush(ctx, idx, &mut buf).await? {
                                book(chunk.len());
                                return Ok(SegmentEnd::Done);
                            }
                            flushed = Instant::now();
                        }
                    }
                }
            }
            buf.extend_from_slice(&piece);
            if buf.len() >= ctx.options.write_buffer || flushed.elapsed() >= FLUSH_EVERY {
                if flush(ctx, idx, &mut buf).await? {
                    book(chunk.len());
                    return Ok(SegmentEnd::Done);
                }
                flushed = Instant::now();
            }
        }
        if seat.should_yield() {
            break 'transfer;
        }
    }

    // Another download on this host waits for its share. Closing the
    // connection first frees the slot without delay; what arrived is
    // written, and the rest of the range stays claimable. The connection is
    // no longer counted from the moment it is closed: by the time its last
    // bytes are written another download may be using the slot.
    drop(res);
    drop(connection);
    drop(receiving);
    if flush(ctx, idx, &mut buf).await? {
        return Ok(SegmentEnd::Done);
    }
    Ok(SegmentEnd::Shared)
}

/// Marks a segment as receiving, for as long as it's alive.
struct Receiving<'a> {
    shared: &'a Shared,
    idx: SegmentIdx,
}

impl<'a> Receiving<'a> {
    fn new(shared: &'a Shared, idx: SegmentIdx) -> Self {
        let receiving = Self { shared, idx };
        receiving.mark(true);
        receiving
    }

    /// Not through [`Shared::with_table`]: it changes nothing about what can
    /// be claimed.
    fn mark(&self, is_receiving: bool) {
        if let Some(table) = self.shared.table().as_mut() {
            table.set_receiving(self.idx, is_receiving);
        }
    }
}

impl Drop for Receiving<'_> {
    fn drop(&mut self) {
        self.mark(false);
    }
}

/// Writes the buffer at the segment's cursor. Returns `true` when the
/// segment is finished (possibly because a steal moved its end forward of
/// the data we had). Does nothing if the download was cancelled.
async fn flush(ctx: &Ctx, idx: SegmentIdx, buf: &mut Vec<u8>) -> Result<bool, EngineError> {
    if ctx.shared.is_cancelled() {
        return Ok(false);
    }
    if buf.is_empty() {
        return Ok(ctx.shared.with_table(|t| t.segment(idx).is_done()));
    }
    let want = buf.len() as u64;
    let (offset, len) = ctx.shared.with_table(|t| t.reserve(idx, want));
    if len > 0 {
        let data = &buf[..len as usize];
        let written = tokio::select! {
            biased;
            written = ctx.file.write_at(offset, data.to_vec()) => written,
            () = ctx.shared.cancelled() => return Ok(false),
        };
        if let Err(e) = written {
            ctx.shared.with_table(|t| t.release(idx));
            let written = ctx.shared.downloaded.load(Ordering::Relaxed);
            let missing = ctx.total.saturating_sub(written);
            return Err(room::write_error(e, ctx.file.path(), missing));
        }
        ctx.shared.with_table(|t| {
            t.commit(idx, len);
            ctx.shared.marks().note(ctx.total, offset, data);
        });
        ctx.shared.downloaded.fetch_add(len, Ordering::Relaxed);
    }
    buf.clear();
    Ok(len < want || ctx.shared.with_table(|t| t.segment(idx).is_done()))
}

/// What [`check_partial`] looks at in the answer to a range request.
#[derive(Debug, Default, Clone, Copy)]
struct Answer<'a> {
    status: StatusCode,
    content_range: Option<&'a str>,
    /// The length of the body, when the server stated it.
    content_length: Option<u64>,
    etag: Option<&'a str>,
    last_modified: Option<&'a str>,
    date: Option<&'a str>,
    encoding: Option<&'a str>,
}

impl<'a> Answer<'a> {
    fn of(res: &'a NetResponse) -> Self {
        let text = |name: header::HeaderName| res.headers().get(name).and_then(|v| v.to_str().ok());
        Self {
            status: res.status(),
            content_range: text(header::CONTENT_RANGE),
            content_length: text(header::CONTENT_LENGTH).and_then(|v| v.trim().parse().ok()),
            etag: text(header::ETAG),
            last_modified: text(header::LAST_MODIFIED),
            date: text(header::DATE),
            encoding: text(header::CONTENT_ENCODING),
        }
    }

    /// Whether the body is the range it says, and not that range packed by
    /// itself ([`Packing`]). A length that agrees shows it, and one that
    /// doesn't is wrong with or without a packing. Without one, it takes a
    /// `probed` server: one that named the same packing when it was asked for
    /// a single byte, and sent that.
    fn check_length(&self, probed: Option<&Encoding>) -> Result<(), EngineError> {
        let encoding = self.encoding.and_then(Encoding::named_by);
        let range = self.content_range.and_then(content_range_len);
        let agrees = match (self.content_length, range) {
            (Some(length), Some(range)) => length == range,
            (Some(_), None) => encoding.is_none(),
            (None, _) => encoding.is_none() || encoding.as_ref() == probed,
        };
        if agrees {
            return Ok(());
        }
        Err(EngineError::protocol(if encoding.is_some() {
            "it packs each part of the file by itself, so they can't be put together"
        } else {
            "it sent a part of the file that isn't as long as it says"
        }))
    }

    /// The validators of this answer; `total` is the size of the whole file
    /// as this answer states it.
    fn seen(&self, total: Option<u64>) -> Seen<'a> {
        Seen {
            total,
            etag: self.etag,
            last_modified: self.last_modified,
            date: self.date,
        }
    }
}

/// A range response must be `206`, come from the file the download started
/// with, start exactly where we asked and bring the bytes of that range.
fn check_partial(
    answer: &Answer<'_>,
    expected_start: u64,
    meta: &mut FileMeta,
    sent_if_range: bool,
) -> Result<(), FetchError> {
    let mut same_file = |total| match meta.compare(answer.seen(total)) {
        Compared::Same => Ok(()),
        Compared::Changed(what) => Err(EngineError::file_changed(what).into()),
        Compared::Unsure(what) => Err(FetchError::AnotherEtag(what)),
    };
    if answer.status != StatusCode::PARTIAL_CONTENT {
        if sent_if_range && answer.status == StatusCode::OK {
            // A 200 to a request with `If-Range` should be the server saying
            // "I have another version, here it is". The whole file is in the
            // body, so its length is the file's size.
            same_file(answer.content_length)?;
            // Nothing it sent differs from our file, so the header is of no
            // use here. With no ETag in the answer the server has none for
            // this file, and could not have matched ours. With our own ETag
            // in it, the server doesn't compare: some caches answer every
            // `If-Range` with what they hold.
            return Err(FetchError::Unconfirmed);
        }
        EngineError::no_content(answer.status)?;
        return Err(EngineError::protocol(format!(
            "expected 206 Partial Content for a range request, got {}",
            answer.status
        ))
        .into());
    }
    let total = answer.content_range.and_then(content_range_total);
    same_file(total)?;
    let start = answer.content_range.and_then(content_range_start);
    if start != Some(expected_start) {
        return Err(EngineError::protocol(match start {
            Some(start) => format!(
                "it sent the file from byte {start} on, but was asked for byte {expected_start}"
            ),
            None => format!(
                "it didn't say which part of the file it sent when asked for byte {expected_start}"
            ),
        })
        .into());
    }
    answer.check_length(meta.encoding.as_ref())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Single-connection downloads (no ranges, or unknown size)
// ---------------------------------------------------------------------------

async fn run_single(
    engine: &Engine,
    request: &DownloadRequest,
    req: SourceRequest,
    info: &ProbeInfo,
    part_path: &Path,
    shared: &Arc<Shared>,
    // The partial file, for as long as it has to be locked. The same one for
    // every attempt. What the last one has written is of no use to the next,
    // which starts from zero.
    held: &mut Option<PartFile>,
) -> Result<Outcome, EngineError> {
    let opts = &request.options;
    // A partial file that is there before the first attempt was reserved
    // for this download, or is its own from an earlier run.
    let Some(reserved) = shared.unless_cancelled(is_there(part_path)).await else {
        return Ok(Outcome::Paused(None));
    };
    // One connection, and it is never given up for another download: with
    // no ranges that would throw away everything received so far.
    let seat = Seat::take(&engine.net, &info.url)?;
    let global = engine.global_limit.share();
    // Every failure here counts, also one after many bytes: without ranges
    // a retry starts from zero, so no attempt builds on the one before.
    let mut failures = 0;
    // Refusals in a row, which are no failures yet: the server may still be
    // counting the connection of the probe, or the one that broke.
    let mut refusals = 0;
    // All bytes of the attempts so far.
    let mut received = 0;
    loop {
        let attempt = Attempt {
            engine,
            request,
            req: &req,
            info,
            shared,
            part_path,
            seat: &seat,
            global: &global,
            held,
        };
        let error = match single_attempt(attempt).await {
            Ok(outcome) => {
                // Wherever the pause met the attempt, also before it had an
                // answer: what an earlier one left can't be resumed.
                if matches!(outcome, Outcome::Paused(_)) {
                    discard(shared, held, reserved);
                }
                return Ok(outcome);
            }
            Err(e) => e,
        };
        let refused = matches!(
            &error,
            EngineError::Net(e) if e.status() == Some(StatusCode::FORBIDDEN)
        );
        if refused {
            if refusals == MAX_REPEATS {
                return Err(EngineError::LinkExpired);
            }
            refusals += 1;
            debug!(refusals, "refused with nobody else at work");
            if wait_or_stop(shared, retry_wait(opts.retry_delay, refusals)).await {
                discard(shared, held, reserved);
                return Ok(Outcome::Paused(None));
            }
            continue;
        }
        refusals = 0;
        if matches!(error, EngineError::DiskFull { .. }) {
            // It can't be resumed, and the disk needs the room.
            discard(shared, held, reserved);
            return Err(error);
        }
        let has_closed = matches!(
            &error,
            EngineError::Net(e) if long_wait(&engine.net, e).is_some()
        );
        if !error.is_transient() || has_closed || failures >= opts.max_retries {
            return Err(error);
        }
        if !error.is_overloaded() {
            // It did get something, though that is thrown away now.
            received += shared.downloaded.load(Ordering::Relaxed);
        } else if shared.limits.is_over(received) {
            return Err(error);
        }
        // No ranges: the only way to retry is from the start.
        failures += 1;
        warn!(%error, failures, "download failed, restarting from zero");
        shared.downloaded.store(0, Ordering::Relaxed);
        let wait = retry_wait(opts.retry_delay, failures).max(asked_wait(&error));
        if wait_or_stop(shared, wait).await {
            discard(shared, held, reserved);
            return Ok(Outcome::Paused(None));
        }
    }
}

/// Drops what was written: a paused download that can't be resumed has no use
/// for it. A `reserved` file stays, empty, because it is what keeps the path
/// for this download.
///
/// Does nothing if the download was cancelled. What happens to the file then is
/// up to [`run`], which needs it open for that.
fn discard(shared: &Shared, held: &mut Option<PartFile>, reserved: bool) {
    if shared.is_cancelled() {
        return;
    }
    if !reserved {
        if let Some(file) = held.take() {
            file.delete();
        }
    } else if let Some(file) = held {
        // If this fails, what was written stays on disk until the next run
        // truncates the file. No reason to fail the pause. It does fail on
        // a full APFS disk, which has no room to note the new length. Only
        // deleting works there, but that would give a reserved path away.
        let _ = file.clear();
    }
}

/// What one try of a single-connection download works with.
struct Attempt<'a> {
    engine: &'a Engine,
    request: &'a DownloadRequest,
    req: &'a SourceRequest,
    info: &'a ProbeInfo,
    shared: &'a Arc<Shared>,
    part_path: &'a Path,
    seat: &'a Seat,
    /// This download's part of the engine-wide speed limit.
    global: &'a RateShare,
    /// Gets the partial file as soon as it is open. The caller discards it
    /// when the attempt ends with a pause.
    held: &'a mut Option<PartFile>,
}

async fn single_attempt(attempt: Attempt<'_>) -> Result<Outcome, EngineError> {
    let Attempt {
        engine,
        request,
        req,
        info,
        shared,
        part_path,
        seat,
        global,
        held,
    } = attempt;
    let net = &engine.net;
    let mut signal = shared.signal.subscribe();
    let permit = tokio::select! {
        biased;
        _ = stopped(&mut signal) => return Ok(Outcome::Paused(None)),
        permit = seat.connection() => permit?,
    };
    let to = Target {
        url: &info.url,
        left_origin: info.left_origin,
        cookies: &info.cookies,
    };
    let (builder, options) = probe::build(net, req, to, None);
    let options = options.note_limits(&shared.limits.notes);
    let mut connection = (shared.traffic.ask(0, 0)).expect("it has nobody to wait for");
    let sent = tokio::select! {
        biased;
        _ = stopped(&mut signal) => return Ok(Outcome::Paused(None)),
        sent = permit.offer(send(net, builder, &options)) => sent,
    };
    let mut res = sent.map_err(|e| {
        // No `Source::refresh` here: without ranges there's nothing to
        // continue, so an expired link just fails this attempt. Whether a
        // 403 is one takes another look.
        if e.is_link_expired() && e.status() != Some(StatusCode::FORBIDDEN) {
            EngineError::LinkExpired
        } else {
            EngineError::from(e)
        }
    })?;
    EngineError::no_content(res.status())?;
    if let Some(total) = res.content_length() {
        shared.total.store(total, Ordering::Relaxed);
    }
    // From this answer and not the probe's: its bytes are the file.
    let packed = probe::info_from_response(&res).packed;

    let expected = shared.total.load(Ordering::Relaxed);
    if expected != UNKNOWN {
        let look = room::check(part_path.to_owned(), expected, expected);
        let Some(has_room) = shared.unless_cancelled(look).await else {
            return Ok(Outcome::Paused(None));
        };
        has_room?;
    }
    let file = match held.as_ref() {
        // Not opened anew: another file can be there by now.
        Some(file) => file.clone(),
        None => held.insert(open_part_file(part_path).await?).clone(),
    };
    let empty = file.blocking(|file| {
        let is_in_place = !matches!(file.is_in_place(false), Ok(false));
        file.clear().map(|()| is_in_place)
    });
    let Some(is_in_place) = shared.unless_cancelled(empty).await else {
        return Ok(Outcome::Paused(None));
    };
    if !is_in_place? {
        return Err(PartFileGone::error(part_path).into());
    }
    let write = async |offset: u64, data: Vec<u8>| {
        let end = offset + data.len() as u64;
        let missing = match expected {
            UNKNOWN => end,
            total => total.max(end),
        } - offset;
        file.write_at(offset, data)
            .await
            .map_err(|e| room::write_error(e, part_path, missing))
    };
    let mut offset = 0u64;
    // `false`: stopped.
    let receive = async {
        let mut buf = Vec::with_capacity(request.options.write_buffer);
        let mut flushed = Instant::now();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = stopped(&mut signal) => return Ok(false),
                chunk = res.chunk() => chunk.map_err(EngineError::from)?,
            };
            let Some(mut chunk) = chunk else {
                break;
            };
            connection.received();
            while !chunk.is_empty() {
                let piece = chunk.split_to(chunk.len().min(PIECE));
                let n = piece.len() as u64;
                buf.extend_from_slice(&piece);
                let limits =
                    async { tokio::join!(global.consume(n), request.options.limit.consume(n)) };
                tokio::select! {
                    biased;
                    _ = stopped(&mut signal) => return Ok(false),
                    _ = limits => {}
                }
                if buf.len() >= request.options.write_buffer || flushed.elapsed() >= FLUSH_EVERY {
                    let len = buf.len() as u64;
                    write(offset, std::mem::take(&mut buf)).await?;
                    offset += len;
                    shared.downloaded.store(offset, Ordering::Relaxed);
                    flushed = Instant::now();
                }
            }
        }
        if !buf.is_empty() {
            let len = buf.len() as u64;
            write(offset, buf).await?;
            offset += len;
            shared.downloaded.store(offset, Ordering::Relaxed);
        }
        Ok::<_, EngineError>(true)
    };
    let mut watch = Watch::new(&file, true);
    let complete = tokio::select! {
        biased;
        () = shared.cancelled() => false,
        received = receive => received?,
        () = watch.gone(request.options.sync_every) => {
            return Err(PartFileGone::error(part_path).into());
        }
    };
    if !complete {
        return Ok(Outcome::Paused(None));
    }

    if expected != UNKNOWN && offset != expected {
        return Err(EngineError::protocol(format!(
            "got {offset} bytes, server promised {expected}"
        )));
    }
    shared.total.store(offset, Ordering::Relaxed);
    tokio::select! {
        biased;
        synced = file.blocking(PartFile::sync) => {
            synced.map_err(|e| room::write_error(e, part_path, 0))?;
        }
        () = shared.cancelled() => return Ok(Outcome::Paused(None)),
    }
    let path = finish(request, file, held, packed).await?;
    info!(path = %path.display(), bytes = offset, "download complete");
    Ok(Outcome::Completed {
        path,
        bytes: offset,
    })
}

#[cfg(test)]
mod tests {
    use allmedia_testkit::ServerConfig;

    use super::*;
    use crate::UrlSource;

    /// A file whose ETag has been seen twice.
    fn meta(etag: Option<&str>, last_modified: Option<&str>) -> FileMeta {
        FileMeta {
            total: 1000,
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
            trust: EtagTrust::Proven,
            encoding: None,
            partial: None,
        }
    }

    /// The same, as it is right after the probe.
    fn probed(etag: Option<&str>, last_modified: Option<&str>) -> FileMeta {
        FileMeta {
            trust: EtagTrust::New { other: None },
            ..meta(etag, last_modified)
        }
    }

    /// What condemns the file in this answer.
    fn difference(m: &FileMeta, seen: Seen<'_>) -> Option<String> {
        match m.clone().compare(seen) {
            Compared::Same => None,
            Compared::Changed(what) => Some(what),
            Compared::Unsure(what) => panic!("undecided: {what}"),
        }
    }

    const OLD: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
    const NEW: &str = "Thu, 22 Oct 2015 09:00:00 GMT";

    #[test]
    fn same_file_when_everything_sent_agrees() {
        let m = meta(Some("\"a\""), Some(OLD));
        let seen = Seen {
            total: Some(1000),
            etag: Some("\"a\""),
            last_modified: Some(OLD),
            date: Some(NEW),
        };
        assert_eq!(difference(&m, seen), None);
        // A server that sends nothing to compare can't contradict us.
        assert_eq!(difference(&m, Seen::default()), None);
        assert_eq!(difference(&meta(None, None), seen), None);
    }

    #[test]
    fn another_size_is_another_file() {
        let seen = Seen {
            total: Some(1001),
            etag: Some("\"a\""),
            ..Seen::default()
        };
        let what = difference(&meta(Some("\"a\""), None), seen).unwrap();
        assert!(what.contains("1000") && what.contains("1001"), "{what}");
    }

    #[test]
    fn another_etag_is_another_file() {
        let m = meta(Some("\"a\""), Some(OLD));
        let seen = |etag| Seen {
            total: Some(1000),
            etag: Some(etag),
            last_modified: Some(OLD),
            date: None,
        };
        assert!(difference(&m, seen("\"b\"")).is_some());
        // Weak and strong forms of one tag name the same bytes.
        assert_eq!(difference(&m, seen("W/\"a\"")), None);
        assert_eq!(
            difference(&meta(Some("W/\"a\""), None), seen("\"a\"")),
            None
        );
    }

    #[test]
    fn matching_etag_outranks_the_date() {
        let seen = Seen {
            etag: Some("\"a\""),
            last_modified: Some(NEW),
            ..Seen::default()
        };
        assert_eq!(difference(&meta(Some("\"a\""), Some(OLD)), seen), None);
    }

    #[test]
    fn another_date_is_another_file_when_there_is_no_etag() {
        let m = meta(None, Some(OLD));
        let seen = Seen {
            last_modified: Some(NEW),
            date: Some("Fri, 23 Oct 2015 10:00:00 GMT"),
            ..Seen::default()
        };
        assert!(difference(&m, seen).is_some());
        // Only one side has an ETag: the dates still decide.
        let with_etag = Seen {
            etag: Some("\"a\""),
            ..seen
        };
        assert!(difference(&m, with_etag).is_some());
    }

    #[test]
    fn a_date_that_is_just_the_time_of_the_answer_is_ignored() {
        let seen = Seen {
            last_modified: Some(NEW),
            date: Some(NEW),
            ..Seen::default()
        };
        assert_eq!(difference(&meta(None, Some(OLD)), seen), None);
    }

    /// An answer with this ETag, at some later time.
    fn named<'a>(etag: &'a str, last_modified: Option<&'a str>) -> Seen<'a> {
        Seen {
            total: Some(1000),
            etag: Some(etag),
            last_modified,
            date: Some("Fri, 23 Oct 2015 10:00:00 GMT"),
        }
    }

    #[test]
    fn three_etags_in_three_answers_mean_nothing() {
        let mut m = probed(Some("\"a\""), None);
        assert!(matches!(
            m.compare(named("\"b\"", None)),
            Compared::Unsure(_)
        ));
        assert_eq!(m.compare(named("\"c\"", None)), Compared::Same);
        assert_eq!(
            (m.trust.clone(), m.etag.clone()),
            (EtagTrust::Useless, None)
        );
        // From now on the size and the date decide.
        assert_eq!(m.compare(named("\"d\"", None)), Compared::Same);
        let longer = Seen {
            total: Some(1001),
            ..named("\"e\"", None)
        };
        assert!(matches!(m.compare(longer), Compared::Changed(_)));
    }

    #[test]
    fn the_same_other_etag_twice_stays_undecided_until_it_is_asked_again() {
        // Two connections that start together both meet the new file. What
        // makes it a changed one is the second answer to one of them.
        let mut m = probed(Some("\"a\""), None);
        for _ in 0..2 {
            assert!(matches!(
                m.compare(named("\"b\"", None)),
                Compared::Unsure(_)
            ));
        }
        assert_eq!(m.etag.as_deref(), Some("\"a\""));
    }

    #[test]
    fn a_date_that_stays_the_same_outvotes_an_etag_seen_once() {
        let mut m = probed(Some("\"a\""), Some(OLD));
        assert_eq!(m.compare(named("\"b\"", Some(OLD))), Compared::Same);
        assert_eq!(m.trust, EtagTrust::Useless);
        // Another date is still another file.
        assert!(matches!(
            m.compare(named("\"c\"", Some(NEW))),
            Compared::Changed(_)
        ));
        // The time of the answer is no such date.
        let mut m = probed(Some("\"a\""), Some(OLD));
        let now = Seen {
            date: Some(OLD),
            ..named("\"b\"", Some(OLD))
        };
        assert!(matches!(m.compare(now), Compared::Unsure(_)));
    }

    #[test]
    fn an_etag_seen_twice_is_believed_for_good() {
        let mut m = probed(Some("\"a\""), Some(OLD));
        assert_eq!(m.compare(named("\"a\"", Some(OLD))), Compared::Same);
        assert!(matches!(
            m.compare(named("\"b\"", Some(OLD))),
            Compared::Changed(_)
        ));
    }

    #[test]
    fn a_resume_goes_by_the_date_where_the_etag_varies() {
        let state = |etag: Option<&str>, last_modified: Option<&str>, etag_varies| ResumeState {
            total: 1000,
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
            etag_varies,
            segments: Vec::new(),
            ..ResumeState::default()
        };
        let info = |last_modified: Option<&str>| ProbeInfo {
            url: Url::parse("http://site.example/f").unwrap(),
            left_origin: false,
            packed: None,
            encoding: None,
            cookies: HopCookies::default(),
            total: Some(1000),
            ranges: true,
            etag: Some("\"new\"".into()),
            last_modified: last_modified.map(str::to_owned),
            filename: "f".into(),
            content_type: None,
        };
        let varying = state(None, Some(OLD), true);
        assert!(varying.matches(&info(Some(OLD))));
        assert!(!varying.matches(&info(Some(NEW))));
        assert!(!varying.matches(&info(None)));
        assert!(!state(None, None, true).matches(&info(None)), "no evidence");
        // A server that never sent an ETag is trusted as before.
        assert!(state(None, None, false).matches(&info(None)));

        // The new ETag is not taken up again, and the note is kept.
        let meta = FileMeta::new(1000, &info(Some(OLD)), Some(&varying));
        assert_eq!((meta.etag, meta.trust), (None, EtagTrust::Useless));
        // Bytes from before a pause make the saved ETag binding.
        let saved = state(Some("\"new\""), None, false);
        let meta = FileMeta::new(1000, &info(None), Some(&saved));
        assert_eq!(meta.trust, EtagTrust::Proven);

        // Records from before there was a note can still be read.
        let old = r#"{"total":1,"etag":null,"last_modified":null,"segments":[]}"#;
        let old: ResumeState = serde_json::from_str(old).unwrap();
        assert!(!old.etag_varies);
        assert!(!serde_json::to_string(&old).unwrap().contains("varies"));
        assert!(serde_json::to_string(&varying).unwrap().contains("varies"));
    }

    /// A `200` with the whole 1000-byte file, as a server sends when it
    /// can't confirm the `If-Range` it was asked with.
    fn whole_file() -> Answer<'static> {
        Answer {
            status: StatusCode::OK,
            content_length: Some(1000),
            ..Answer::default()
        }
    }

    #[test]
    fn a_whole_file_that_does_not_differ_does_not_condemn_ours() {
        // The server has no ETag for the file, so it could not have matched
        // ours, or it doesn't compare. Asking again without If-Range is the
        // way on.
        let m = meta(Some("\"a\""), Some(OLD));
        let unconfirmed = |answer| {
            matches!(
                check_partial(&answer, 0, &mut m.clone(), true),
                Err(FetchError::Unconfirmed)
            )
        };
        assert!(unconfirmed(whole_file()));
        // Neither does it need to state the length, or repeat the date.
        assert!(unconfirmed(Answer {
            content_length: None,
            last_modified: Some(OLD),
            ..whole_file()
        }));
        // Our own ETag, also as a weak one.
        for etag in ["\"a\"", "W/\"a\""] {
            assert!(unconfirmed(Answer {
                etag: Some(etag),
                ..whole_file()
            }));
        }
    }

    #[test]
    fn a_whole_file_that_differs_is_a_changed_file() {
        let m = meta(Some("\"a\""), Some(OLD));
        let changed = |answer| {
            matches!(
                check_partial(&answer, 0, &mut m.clone(), true),
                Err(FetchError::Other {
                    error: EngineError::FileChanged(_),
                    ..
                })
            )
        };
        assert!(changed(Answer {
            etag: Some("\"b\""),
            ..whole_file()
        }));
        assert!(changed(Answer {
            content_length: Some(1001),
            ..whole_file()
        }));
        assert!(changed(Answer {
            last_modified: Some(NEW),
            ..whole_file()
        }));
    }

    #[test]
    fn a_whole_file_is_never_taken_for_a_range() {
        let m = meta(Some("\"a\""), None);
        let refused = |answer, sent_if_range| {
            matches!(
                check_partial(&answer, 0, &mut m.clone(), sent_if_range),
                Err(FetchError::Other {
                    error: EngineError::Protocol(_),
                    ..
                })
            )
        };
        // No If-Range was sent, so a 200 is no answer to it: the server just
        // doesn't do ranges here.
        let ours = Answer {
            etag: Some("\"a\""),
            ..whole_file()
        };
        assert!(refused(whole_file(), false));
        assert!(refused(ours, false));
    }

    #[test]
    fn a_range_of_our_file_is_accepted() {
        let m = meta(Some("\"a\""), None);
        let range = Answer {
            status: StatusCode::PARTIAL_CONTENT,
            content_range: Some("bytes 100-199/1000"),
            content_length: Some(100),
            etag: Some("\"a\""),
            ..Answer::default()
        };
        assert!(check_partial(&range, 100, &mut m.clone(), true).is_ok());
        // A server without an ETag can't contradict us.
        let bare = Answer {
            etag: None,
            ..range
        };
        assert!(check_partial(&bare, 100, &mut m.clone(), false).is_ok());
        assert!(matches!(
            check_partial(&range, 200, &mut m.clone(), true),
            Err(FetchError::Other {
                error: EngineError::Protocol(_),
                ..
            })
        ));
        // The words are read by users.
        let words = |answer: Answer<'_>| match check_partial(&answer, 200, &mut m.clone(), true) {
            Err(FetchError::Other { error, .. }) => error.to_string(),
            other => panic!("expected an error, got {other:?}"),
        };
        assert_eq!(
            words(range),
            "server error: it sent the file from byte 100 on, but was asked for byte 200"
        );
        let nowhere = Answer {
            content_range: None,
            ..range
        };
        assert_eq!(
            words(nowhere),
            "server error: it didn't say which part of the file it sent when asked for byte 200"
        );
        let other = Answer {
            etag: Some("\"b\""),
            ..range
        };
        assert!(matches!(
            check_partial(&other, 100, &mut m.clone(), true),
            Err(FetchError::Other {
                error: EngineError::FileChanged(_),
                ..
            })
        ));
    }

    #[test]
    fn a_range_that_was_packed_by_itself_is_refused() {
        let range = |encoding, content_length| Answer {
            status: StatusCode::PARTIAL_CONTENT,
            content_range: Some("bytes 100-199/1000"),
            content_length,
            encoding,
            ..Answer::default()
        };
        let (gzip, weird) = (Some("gzip"), Some("weird"));
        for (probed, answer, accepted) in [
            // As many bytes as the range has.
            (gzip, range(gzip, Some(100)), true),
            (None, range(gzip, Some(100)), true),
            (None, range(weird, Some(100)), true),
            (gzip, range(gzip, Some(61)), false),
            (None, range(gzip, Some(123)), false),
            // Also where nobody knows the packing, or none is named.
            (weird, range(weird, Some(61)), false),
            (None, range(None, Some(61)), false),
            // It doesn't say how many: then the probe has to have seen it.
            (gzip, range(gzip, None), true),
            (weird, range(weird, None), true),
            (None, range(gzip, None), false),
            (None, range(weird, None), false),
            (Some("br"), range(gzip, None), false),
            (weird, range(gzip, None), false),
            (weird, range(Some("binary"), None), false),
            (None, range(None, None), true),
            (None, range(Some("identity"), None), true),
        ] {
            let mut meta = FileMeta {
                encoding: probed.and_then(Encoding::named_by),
                ..meta(None, None)
            };
            let checked = check_partial(&answer, 100, &mut meta, false);
            assert_eq!(checked.is_ok(), accepted, "{probed:?} {answer:?}");
        }
    }

    #[test]
    fn a_slow_disk_rests_longer_but_not_for_ever() {
        let every = Duration::from_secs(2);
        let rest = |millis| rest_after(Duration::from_millis(millis), every).as_millis();
        assert_eq!(rest(5), 2000);
        assert_eq!(rest(500), 5000);
        assert_eq!(rest(4000), 10_000);
        assert_eq!(rest(60_000), 10_000);
        let seldom = Duration::from_secs(60);
        assert_eq!(rest_after(Duration::from_secs(4), seldom), seldom);
    }

    /// Pauses a download whose first sync is still not done, and does
    /// `meanwhile` with its partial file. Returns what the state said when
    /// the download could have been left alone (`None` if it never could),
    /// what it says at the end, and how much was written.
    ///
    /// `goes`: how that sync and those after it go at last. `None`: they
    /// are not done before the download has ended.
    async fn paused_on_a_slow_disk(
        name: &str,
        meanwhile: impl FnOnce(&Path),
        goes: Option<io::Result<()>>,
    ) -> (Option<u64>, u64, u64) {
        // The server sends whole pieces of 16 KiB.
        const HELD: u64 = 20 * 16 * 1024;
        let name = format!("allmedia-engine-slow-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let server = allmedia_testkit::serve(ServerConfig::new(4 << 20)).await;
        let _held = server.hold("/file.bin", HELD);
        let source = Arc::new(UrlSource::new(server.url()));
        let mut request = DownloadRequest::new(source, dir.join("out.bin"));
        request.options.connections = 2;
        request.options.sync_every = Duration::from_millis(10);
        let (tell, gate) = std::sync::mpsc::channel();
        let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
        let handle = Engine::new(net).start(request);
        *handle.shared.synced.gate.lock().unwrap() = Some(gate);
        let control = handle.control();
        let until = async |done: &dyn Fn() -> bool| {
            let wait = async {
                while !done() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let limit = Duration::from_secs(120);
            tokio::time::timeout(limit, wait).await.expect("too long");
        };
        let claimed = || control.resume_state().unwrap().downloaded();
        until(&|| control.progress().downloaded >= 2 * HELD).await;
        assert_eq!((claimed(), control.awaits_disk()), (0, false));

        control.pause();
        meanwhile(&dir.join("out.bin.part"));
        until(&|| control.awaits_disk() || handle.is_finished()).await;
        let could_leave = control.awaits_disk().then(&claimed);
        if could_leave.is_some() {
            // It writes no more, so the next run can begin.
            let next = PartFile::open_existing(&dir.join("out.bin.part"));
            assert!(next.expect("not in use").is_some());
        }
        if let Some(goes) = goes {
            assert!(!handle.is_finished());
            tell.send(goes).unwrap();
            drop(tell);
        } else {
            until(&|| handle.is_finished()).await;
            drop(tell);
        }
        let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
            panic!("not paused");
        };
        let _ = std::fs::remove_dir_all(&dir);
        (
            could_leave,
            state.downloaded(),
            control.progress().downloaded,
        )
    }

    /// Where files can't be locked, a download goes on without that.
    #[tokio::test]
    async fn a_file_system_without_locks_is_good_enough() {
        for ranges in [true, false] {
            let name = format!(
                "allmedia-engine-without-locks-{ranges}-{}",
                std::process::id()
            );
            let dir = std::env::temp_dir().join(name);
            let config = ServerConfig {
                ranges,
                ..ServerConfig::new(1 << 20)
            };
            let server = allmedia_testkit::serve(config).await;
            let gate = server.hold("/file.bin", 100 << 10);
            let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
            let start = |resume| {
                let source = Arc::new(UrlSource::new(server.url()));
                let mut request = DownloadRequest::new(source, dir.join("out.bin"));
                request.resume = resume;
                Engine::new(net.clone()).start(request)
            };
            let handle = start(None);
            gate.holds(1).await;
            handle.pause();
            let Outcome::Paused(state) = handle.wait().await.unwrap() else {
                panic!("not paused");
            };
            assert_eq!(state.is_some(), ranges);
            gate.open();
            let ended = start(state).wait().await.unwrap();
            assert!(matches!(ended, Outcome::Completed { .. }), "{ended:?}");
            assert!(std::fs::read(dir.join("out.bin")).unwrap() == *server.body);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// How many files of this process are the one at `path`.
    #[cfg(unix)]
    fn times_open(path: &Path) -> usize {
        use std::os::unix::fs::MetadataExt;
        // Not by the device: macOS names another one there.
        let id = |path: &Path| std::fs::metadata(path).map(|m| (m.len(), m.ino()));
        let ours = id(path).unwrap();
        let open = std::fs::read_dir("/dev/fd").unwrap();
        let open = open.filter_map(|fd| id(&fd.ok()?.path()).ok());
        open.filter(|there| *there == ours).count()
    }

    /// The disk is in the middle of a sync, or of the last one, and stays so
    /// until the test is over.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_download_that_is_cancelled_waits_for_no_disk_and_closes_its_file() {
        for (n, is_paused) in [false, true].into_iter().enumerate() {
            let name = format!("allmedia-engine-cancel-{n}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let part = dir.join("out.bin.part");
            let server = allmedia_testkit::serve(ServerConfig::new(4 << 20)).await;
            let held = server.hold("/file.bin", 320 << 10);
            let source = Arc::new(UrlSource::new(server.url()));
            let mut request = DownloadRequest::new(source, dir.join("out.bin"));
            request.options.connections = 2;
            request.options.sync_every = Duration::from_millis(10);
            let (tell, gate) = std::sync::mpsc::channel();
            let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
            let handle = Engine::new(net).start(request);
            let shared = handle.shared.clone();
            *shared.synced.gate.lock().unwrap() = Some(gate);
            let limit = Duration::from_secs(120);
            let at_gate = async {
                held.holds(2).await;
                while shared.synced.gate.try_lock().is_ok() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(limit, at_gate).await.expect("a sync");
            assert_eq!(times_open(&part), 1);

            if is_paused {
                handle.pause();
            }
            handle.cancel();
            // Nothing brings it back.
            handle.pause();
            let ended = tokio::time::timeout(limit, handle.wait()).await;
            assert_eq!(ended.expect("it waits").unwrap(), Outcome::Paused(None));
            assert!(shared.synced.gate.try_lock().is_err(), "still held");
            assert_eq!(times_open(&part), 0, "paused: {is_paused}");
            assert_eq!(shared.synced.known().0[0].downloaded, 0);
            std::fs::remove_dir_all(&dir).unwrap();
            drop(tell);
        }
    }

    #[tokio::test]
    async fn a_slow_disk_costs_nothing_and_one_that_fails_what_it_had_not_taken() {
        let nothing = |_: &Path| {};
        let gone = |part: &Path| std::fs::remove_file(part).unwrap();
        let broken = Err(io::Error::other("pulled out"));
        let (slow, failed, away) = tokio::join!(
            paused_on_a_slow_disk("slow", nothing, Some(Ok(()))),
            paused_on_a_slow_disk("failed", nothing, Some(broken)),
            paused_on_a_slow_disk("away", gone, None),
        );
        let (could_leave, end, written) = slow;
        assert!(written > 0);
        assert_eq!((could_leave, end), (Some(written), written));

        let (could_leave, end, written) = failed;
        assert_eq!((could_leave, end), (Some(written), 0));

        // It is not even waited for.
        let (could_leave, end, _) = away;
        assert_eq!((could_leave, end), (None, 0));
    }

    #[test]
    fn retry_waits_double_up_to_a_cap() {
        let base = Duration::from_millis(500);
        let waits: Vec<u64> = (1..=8)
            .map(|n| retry_wait(base, n).as_millis() as u64)
            .collect();
        assert_eq!(waits, [500, 1000, 2000, 4000, 8000, 16000, 16000, 16000]);
        assert_eq!(retry_wait(Duration::from_millis(10), 3).as_millis(), 40);
    }

    #[test]
    fn only_a_strong_etag_goes_into_if_range() {
        assert_eq!(strong_etag("\"a\""), Some("\"a\""));
        assert_eq!(strong_etag("W/\"a\""), None);
        assert_eq!(strong_etag("a"), None, "not a valid tag");
        assert_eq!(strong_etag("\""), None, "one quote is not a tag");
    }
}
