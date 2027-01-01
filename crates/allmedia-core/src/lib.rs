//! The All Media Downloader core: the job list, the download queue, settings
//! and events. Every UI (desktop, CLI, a future daemon) talks to the app only
//! through [`CoreHandle`].
//!
//! ## Links to pages
//!
//! Every new job first goes through the extractors ([`CoreConfig::extractors`]).
//! A link to a page with video or audio downloads one file, named after the
//! media's title; a link to an ordinary file downloads as it is.
//!
//! A link to several items (an album, a folder, a post with more than one
//! video) becomes one job for each, in the place of the job that was added:
//! the UIs hear of the new jobs and then that the first one is gone. Each
//! knows its [`JobDetails::playlist`]. Lists inside lists are followed three
//! deep, and one link becomes 10,000 jobs at most.
//!
//! Where a site serves the picture and the sound apart, or as an HLS or DASH
//! stream, all of it is downloaded and then put together
//! ([`JobState::Finalizing`]). The media backends do that: Cutlass, which is
//! part of the app, and an ffmpeg that is installed on the machine
//! ([`settings::Values::ffmpeg`]) for what Cutlass can't do. The job is one
//! download all the same: one progress, one pause, one file at the end.
//! Until then its parts are in a folder `.amd-<job>` beside that file.
//!
//! The format is picked by the job's own selector ([`AddRequest::format`])
//! or by the default quality in the settings. The first pick stays with the
//! job: a resume, a restart of the app and a refreshed link all take the same
//! format again (or the same two), and a job whose format the page no longer
//! offers fails ([`FailureKind::FormatGone`]) instead of quietly taking
//! another.
//!
//! Download links found on a page expire. When a server refuses one in the
//! middle of a download, the page is looked at again and the download goes
//! on with the fresh link, if it leads to the same file.
//!
//! Sites change, and then their extractor has to. With
//! [`CoreConfig::live_fixes`] it can be repaired without a release of the
//! app: the core fetches signed files with newer values and scripts, and a
//! page that an extractor doesn't understand any more is tried once more when
//! there is something new.
//!
//! ## Links caught in a browser
//!
//! A link can come with the page it was caught on ([`AddRequest::page`]). If
//! the page's site has an extractor, the page is read first, and what it has
//! is the download. If it has nothing (it is a feed, the post is gone, the
//! site wants a sign-in), the caught link is used instead. It is used at once
//! for a page of any other site, and if it is a document, a picture or
//! another file that no player loads. The page's title then names what has no
//! name of its own. Protected media stays protected: the caught link is no
//! way around that, and on YouTube it is none around any other answer. Which
//! of the two links a job went for stays with it.
//!
//! For the user's categories a download is from the site of its page as well
//! as from that of its link: a site's videos are often on a host of another
//! name.
//!
//! ## What a job knows
//!
//! [`JobView::details`] carries what the core has learned about a job: the
//! title, the site, the chosen format, its place in the queue, and for a
//! failed job the [`FailureKind`], which tells a UI what to offer
//! (sign in, try later, nothing). [`FailureFacts`] beside it have what else
//! is known, as numbers and not as words. It is saved with the job.
//!
//! Its small picture ([`JobDetails::picture`]) is a file on this machine, in
//! a folder beside the database. It is fetched when the page has been read,
//! and [`CoreEvent::Changed`] tells when it is there. A download never waits
//! for it. [`CoreHandle::picture`] gets one for a link without a job.
//!
//! Which bytes of a file are on disk is in [`JobProgress::ranges`] while the
//! job runs, and in [`JobDetails::ranges`] while it does not.
//!
//! [`CoreHandle::inspect`] looks at a link without downloading it: the
//! media and its formats, with the one a download would take. The types it
//! answers with are re-exported here, so an app needs no other crate to
//! read them.
//!
//! ## What is true for all of them
//!
//! [`CoreHandle::conditions`] has what is not about one job, and
//! [`CoreEvent::Conditions`] tells when it changes: how much room is on the
//! disks the downloads go to, and whether what runs still fits
//! ([`DiskSpace::is_low`]). A job that failed because its disk was full says
//! when there is room for it again ([`JobDetails::has_room`]).
//!
//! It also has whether there is no network at all
//! ([`Conditions::no_network`]). Jobs that fail for that reason are marked
//! ([`JobDetails::waits_for_network`]), the queue stands still, and all of
//! them go on by themselves when the network is back, or at the next of the
//! schedule's times. A paused job stays paused.
//!
//! ## Letting the user choose
//!
//! A job added with [`AddRequest::ask`] is read first and then, if the user
//! is to be asked about such a link, waits, out of the queue, until
//! [`CoreHandle::choose`] says which format to take, or which items of a
//! list. The wait outlives a restart.
//!
//! Before that, [`CoreHandle::offers`] tells what each quality would take and
//! which formats can be downloaded here, [`CoreHandle::set_folder`] changes
//! where the file goes, and [`JobDetails::batch`] tells which links were
//! added together ([`CoreHandle::add_many`]).
//!
//! ## Torrents
//!
//! A magnet link, a torrent file ([`AddRequest::torrent`]) and a link that
//! leads to one become jobs like all others: they wait in the same queue, and
//! the speed limit holds for them and the rest together. With
//! [`AddRequest::ask`] such a job waits until its files are chosen
//! ([`Choice::Torrent`]); before that nothing is written into the download
//! folder.
//!
//! When it has its files the job is [`JobState::Completed`] and gives its
//! place in the queue away, and the torrent goes on sending until it has
//! given enough ([`settings::Values::seed_ratio`],
//! [`settings::Values::seed_time`]). [`JobDetails::torrent`] says how it is
//! doing, and [`CoreHandle::torrent`] tells everything about one.
//! [`CoreHandle::set_torrent_limits`] gives one torrent limits of its own.
//!
//! All of them share one session, which has one port and starts with the
//! first torrent ([`CoreConfig::torrents`]).
//!
//! ## Posts that need a login
//!
//! The user can hand over the cookies of one site at a time, from a
//! `cookies.txt` ([`CoreHandle::read_cookies_file`]) or through the browser
//! extension ([`CoreHandle::import_cookies`]). They go to that site alone, and
//! a download that failed for a login ([`FailureKind::SignInNeeded`]) can then
//! be resumed. If it fails like that again, [`FailureFacts::cookies_sent`] says
//! that they were sent. The core never opens a browser's own cookies.
//!
//! ## Links that have expired
//!
//! When a server refuses the link of a job, a fresh one is looked for on the
//! page of its site. A link that only the browser can get
//! ([`JobDetails::fresh_link`]) is asked for with
//! [`CoreHandle::wait_for_fresh_link`]: the next link that is added from the
//! job's page and leads to the same file is the job's, which goes on with it.
//! [`CoreHandle::use_link`] takes one that the user has already.
//!
//! ## Queues
//!
//! Every job is in one queue ([`JobDetails::queue`]). The main one always
//! exists, and takes what is added without another ([`AddRequest::queue`]). The
//! user can make more ([`CoreHandle::add_queue`]). Each fills its own number of
//! places in the order of the list, whatever runs in the others. The speed
//! limit and the schedule count for all of them together.
//!
//! - **The number of the main queue** is a setting
//!   ([`settings::Values::downloads_at_once`]). It can be stopped, but has no
//!   name and can't be deleted.
//! - **A stopped queue** ([`CoreHandle::stop_queue`]) starts nothing. What runs
//!   in it is not paused: it goes on to its end. The others stay
//!   [`JobState::Queued`], and don't keep [`CoreEvent::AllFinished`] from being
//!   sent. [`CoreHandle::pause_all`] and [`CoreHandle::resume_all`] are about
//!   the jobs of every queue and neither stop nor start one.
//! - **Moving a job** ([`CoreHandle::move_to_queue`]) interrupts nothing.
//!   Deleting a queue moves its jobs to the main one.
//! - **The jobs for the items of a list** are in the queue of the list's job. In
//!   a stopped one they wait.
//!
//! [`CoreEvent::Queues`] tells of the queues, [`CoreEvent::Changed`] of the jobs
//! that are in another or have another place.
//!
//! ## Settings
//!
//! The core holds the user's [`Settings`] and keeps them in the database.
//! [`CoreHandle::settings`] reads them and [`CoreHandle::change_setting`]
//! changes one; whoever changed it, every listener is told
//! ([`CoreEvent::Settings`]). A change is saved before it is confirmed, and
//! what the core acts on takes effect at once:
//!
//! - the speed limit, for what is running too;
//! - how many downloads of the main queue run at once: more start right away,
//!   and none that runs is stopped when there are to be fewer;
//! - the folder and the connections, for downloads that are added from then
//!   on;
//! - the default quality, for downloads whose format isn't picked yet;
//! - the path to ffmpeg, for downloads that begin or go on from then on.
//!   Those that failed for want of it ([`FailureKind::NeedsFfmpeg`]) can be
//!   resumed; nothing starts by itself;
//! - the schedule and its speed limits, the categories, and the command after
//!   a download: see below.
//!
//! What an app gives in [`CoreConfig`] counts instead, for one run, and is
//! never saved. The README of this crate has the settings that are only kept
//! so far.
//!
//! ## The user's timetable
//!
//! What the user has set to happen by itself, unless
//! [`CoreConfig::timetable`] turns all of it off:
//!
//! - **The schedule.** Outside of its times nothing is downloaded. A job is
//!   then [`JobState::Queued`] like any other, with [`JobDetails::scheduled`].
//!   What runs when a time is over is paused with its progress and goes on at
//!   the next one; what the user paused stays paused. A torrent that is
//!   complete does not send either.
//!   [`CoreHandle::start_now`] starts a job anyway. A page that the user is to
//!   be asked about is read at any time, so that they are asked while they
//!   are there.
//! - **The speed limit** in force is the smaller of the general one and that
//!   of the time ([`settings::slower`]).
//! - **The categories.** A download without a folder of its own goes to that
//!   of its category ([`AddRequest::dir`]). A file stays where it is when the
//!   rules change. [`CoreHandle::goes_to`] says which folder it is before the
//!   user chooses what to download.
//! - **After each download** the core runs the user's command
//!   ([`settings::read_command`]) with the path of the file as the last
//!   argument, and sends [`CoreEvent::Finished`].
//! - **After the last one** it sends [`CoreEvent::AllFinished`].
//!
//! To open a file, to show it, and to ask whether the computer is to sleep are
//! for the app.
//!
//! ## Threading
//!
//! The core runs on its own tokio runtime ([`Core::start`]) or inside an
//! existing one ([`Core::spawn`]). [`CoreHandle`]'s methods are `async` but
//! only use tokio's channels, which work from any executor, so a gpui view
//! can `await` them directly.
//!
//! ## Events
//!
//! [`CoreHandle::subscribe`] returns a broadcast receiver. Job changes arrive
//! as they happen; progress for all running jobs arrives as one batched
//! [`CoreEvent::Progress`] about 10 times a second. When the queue moves,
//! the jobs in it hear of their new places in the same rhythm, the front of
//! the queue first. If a receiver falls behind it gets `RecvError::Lagged`;
//! call [`CoreHandle::list`] and [`CoreHandle::conditions`] to resync.

mod actor;
mod caught;
mod choice;
mod cookies;
mod error;
mod failure;
mod fresh;
mod link_kind;
mod list;
mod live;
mod media;
mod meta;
mod naming;
mod pick;
mod preferences;
mod queues;
mod ranges;
mod row_facts;
mod saved;
mod source;
mod task;
mod timetable;
mod tools;
mod torrents;
mod waits;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

pub use allmedia_engine::Packing;
pub use allmedia_extract::{
    Preset, Registry, Selection, Selector, Url,
    types::{
        Author, FileInfo, Format, FormatKind, Headers, LeftOut, LeftOutReason, MediaInfo, Playlist,
        PlaylistEntry, Protocol, Subtitle, Thumbnail,
    },
};
pub use allmedia_media::MediaRouter;
pub use allmedia_media_ffmpeg::PassedOver;
pub use allmedia_net::Limiting;
use allmedia_net::NetConfig;
/// Everything about the settings: what each can be, the rules of categories
/// and of the schedule. The types that are needed most are here at the top
/// too.
pub use allmedia_settings as settings;
pub use allmedia_settings::{AskQuality, Change, Invalid, Limit, Quality, Settings};
pub use allmedia_store::{JobId, JobState, QueueId, local_offset};
pub use allmedia_thumbs::{Format as PictureFormat, Thumb as Picture};
pub use allmedia_torrent::session::PeerSource as TorrentPeerSource;
pub use caught::CaughtPage;
pub use cookies::{
    CookiePlace, CookieReason, CookieSite, CookieSource, CookiesError, CookiesFile, CookiesFrom,
    RefusedCookie, SiteInFile,
};
pub use error::CoreError;
pub use failure::{
    DiskFull, DiskProblem, Failure, FailureFacts, FailureKind, TorrentProblem, Unreached,
};
use fresh::Adds;
pub use fresh::{Added, FreshLink};
pub use link_kind::LinkKind;
pub use live::{LiveFixes, LiveSources, LiveStatus, PublicKey};
pub use media::{ExpectedSize, FormatOffer, Inspection, Offers};
pub use meta::FormatPick;
pub use preferences::selector_for;
use queues::QueueCommand;
pub use queues::{MAX_QUEUE_NAME, MAX_QUEUES, Queue, QueueChange, QueueProblem};
pub use ranges::JobRange;
pub use row_facts::{Conditions, DiskLook, DiskSpace, LookAtDisk, TakenPort, Watch};
use source::raised;
pub use timetable::{Clock, SystemClock, category_folder};
use tokio::{
    runtime::Runtime,
    sync::{broadcast, mpsc, oneshot, watch},
};
pub use torrents::{
    FilePriority, LimitsInForce, SeedLimit, SeedingEnd, TorrentCondition, TorrentConfig,
    TorrentDetails, TorrentEntry, TorrentFacts, TorrentFile, TorrentFileState, TorrentInfo,
    TorrentLimits, TorrentPeer, TorrentStage, TorrentTracker, TorrentTrouble,
};
use torrents::{TorrentCommand, asked::Adding};
pub use waits::Waits;

/// How the core is set up. Built by the app from its config/paths.
///
/// Some of it can be set by the user too ([`Settings`]). There `None` leaves
/// it to the settings. What is given here counts instead of them for as long
/// as this core runs, also when the setting is changed meanwhile. It is not
/// written into the settings: they stay what the user has made them, and
/// count again at the next start without it.
#[derive(Debug, Clone)]
pub struct CoreConfig {
    /// SQLite file. `None` keeps everything in memory (tests, one-shot CLI use).
    pub database: Option<PathBuf>,
    /// The system's Downloads folder, where new downloads go for as long as
    /// neither [`CoreConfig::save_to`] nor the settings name another one.
    pub download_dir: PathBuf,
    /// The folder for new downloads, instead of [`settings::Values::save_to`].
    /// It counts for the categories too: see [`category_folder`]. And for the
    /// downloads of earlier runs that have not begun, unless the user has named
    /// a folder for them; they go back to their own if they don't begin in
    /// this run either.
    pub save_to: Option<PathBuf>,
    /// Downloads running at the same time; the rest wait in the queue.
    /// Instead of [`settings::Values::downloads_at_once`].
    pub max_active: Option<usize>,
    /// Connections per download, instead of [`settings::Values::connections`].
    ///
    /// If it is more than [`NetConfig::max_connections_per_host`] in
    /// [`CoreConfig::net`], so many go to one server, for one download could
    /// not have as many otherwise.
    pub connections: Option<usize>,
    /// Bytes per second across all downloads, 0 for no limit. Instead of
    /// [`settings::Values::limit_download`].
    pub speed_limit: Option<u64>,
    pub net: NetConfig,
    /// Continue downloads that were running when the app last quit.
    pub resume_on_start: bool,
    /// How often progress events are sent.
    pub progress_interval: Duration,
    /// How often running downloads' progress is saved to the database, and
    /// their files are synced to the disk: only what is there is saved as
    /// progress, so a crash or a power cut costs about twice this.
    pub save_interval: Duration,
    /// Extractors that find the media behind a link.
    pub extractors: Registry,
    /// Repairs for them that come without a release of the app. `None`:
    /// nothing is fetched, and they stay as they are.
    pub live_fixes: Option<LiveFixes>,
    /// Which format to download, in the selector language of
    /// [`allmedia_extract::Selector`]. Instead of
    /// [`settings::Values::default_quality`].
    pub format: Option<String>,
    /// The ffmpeg program to use, instead of [`settings::Values::ffmpeg`].
    /// Where neither names one, or that one can't be used, it is looked for
    /// in the usual places. The app never installs one; without it, what
    /// only ffmpeg can put together is left out
    /// ([`FailureKind::NeedsFfmpeg`]).
    pub ffmpeg: Option<PathBuf>,
    /// The folders ffmpeg is looked for in, instead of `PATH` and the usual
    /// places of this system. A path that was set is tried first all the
    /// same. For tests, which must not depend on what is installed.
    pub ffmpeg_folders: Option<Vec<PathBuf>>,
    /// The media backends to use instead of the app's own: Cutlass, then
    /// ffmpeg. For tests, and for a build with other backends.
    pub media: Option<MediaRouter>,
    /// Fetch the small picture of each download ([`JobDetails::picture`])
    /// and keep it in the folder `thumbnails` beside the database. On unless
    /// it is turned off, for an app that shows none. A core without a
    /// database has no place for them and fetches none.
    pub pictures: bool,
    /// Keep the cookies that the user hands over
    /// ([`CoreHandle::import_cookies`]) in the file `cookies.json` beside the
    /// database, which only the user can read. On unless it is turned off, for
    /// an app that takes none: then nothing is read or written there. Without
    /// a file they are forgotten when the core ends.
    pub cookies: bool,
    /// When there is no network, downloads wait for it and then go on by
    /// themselves ([`Conditions::no_network`]). Off for a program that is to
    /// end when nothing more can be done: there each of them just fails.
    pub wait_for_network: bool,
    /// How the core looks at the disks and for the network.
    pub watch: Watch,
    /// How long it waits for a lock, a refusal or a download that is to stop.
    pub waits: Waits,
    /// Whether what the user has set to happen by itself does: the schedule,
    /// the folders of the categories, and what follows a download. On, unless
    /// it is turned off. Then downloads run at any time and go to the folder
    /// for new downloads, no command is run, and none of
    /// [`CoreEvent::Finished`], [`CoreEvent::AllFinished`] and
    /// [`CoreEvent::MoreToDo`] is sent. For a program that is given one thing
    /// to do, such as the command line.
    pub timetable: bool,
    /// The clock that the schedule goes by. For tests.
    pub clock: Arc<dyn Clock>,
    /// How torrents reach others: the port, the DHT and how patient they are.
    pub torrents: TorrentConfig,
}

/// What [`Quality::Best`], the default quality, takes: the best video with
/// the best sound, joined if the site serves them apart, else the best file
/// with both, else the best audio.
///
/// Which formats count is decided by what can be downloaded here. What no
/// media backend can put together is passed over for the next best, so the
/// same media can be a 1080p file on one machine and a larger one where
/// ffmpeg is installed.
///
/// Two more cases are decided by what the media is, not by this text. A
/// media with no sound in any format (a GIF post) downloads its best video.
/// A media whose video exists but can't be had with its sound fails
/// ([`FailureKind::NeedsFfmpeg`], [`FailureKind::NeedsStreams`]) and is not
/// replaced by its sound alone.
pub const DEFAULT_FORMAT: &str = "bv*+ba/b/ba";

impl CoreConfig {
    /// Leaves everything that can be set to the settings. `download_dir` is
    /// the system's Downloads folder.
    pub fn new(download_dir: impl Into<PathBuf>) -> Self {
        Self {
            database: None,
            download_dir: download_dir.into(),
            save_to: None,
            max_active: None,
            connections: None,
            speed_limit: None,
            net: NetConfig::default(),
            resume_on_start: true,
            progress_interval: Duration::from_millis(100),
            save_interval: Duration::from_secs(2),
            extractors: allmedia_extractors::registry(),
            live_fixes: None,
            format: None,
            ffmpeg: None,
            ffmpeg_folders: None,
            media: None,
            pictures: true,
            cookies: true,
            wait_for_network: true,
            watch: Watch::default(),
            waits: Waits::default(),
            timetable: true,
            clock: Arc::new(SystemClock),
            torrents: TorrentConfig::default(),
        }
    }
}

/// What a look for ffmpeg came to ([`CoreHandle::ffmpeg`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ffmpeg {
    /// The one that is used, if there is one.
    pub used: Option<FfmpegProgram>,
    /// The files that were tried before it and not taken, each with the
    /// reason. The one that the settings name is the first of them when it is
    /// of no use.
    pub passed_over: Vec<PassedOver>,
}

/// An ffmpeg that can be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegProgram {
    pub path: PathBuf,
    /// As it says it itself: `8.1.1`.
    pub version: String,
}

/// A new download. Its `Debug` output has the hosts of its links and the names
/// of its headers, and nothing else of them.
#[derive(Clone)]
pub struct AddRequest {
    pub url: String,
    /// Request headers that came with the link, such as the `Cookie` and
    /// `Referer` a browser had for it. They are sent with every request for
    /// the link and, while its page is read and its media downloaded, to
    /// the link's own origin (scheme, host and port), never to another.
    /// Headers that belong to a single request (`Host`, `Range`,
    /// `Accept-Encoding`, `Connection`) are left out.
    pub headers: Vec<(String, String)>,
    /// The page the link was caught on, if a browser gave it. What that
    /// means is said [above](crate#links-caught-in-a-browser). The headers
    /// are those of the link: the page gets them only if it is on the same
    /// origin.
    pub page: Option<CaughtPage>,
    /// Folder. The file goes there whatever its category is.
    ///
    /// Without one it goes to the folder of its category
    /// ([`settings::Values::categories`]) or, if it has none, to the one for
    /// new downloads ([`settings::Values::save_to`]). That is decided for good
    /// when its name is known, before the first byte is saved. Until then
    /// [`JobDetails::folder`] is where it would go by what is known.
    pub dir: Option<PathBuf>,
    /// Filename; defaults to the server's. A list of several items doesn't
    /// use it.
    ///
    /// Whoever has the name keeps it: if there is a file already, or a
    /// download that is to become one, the job's is numbered (`x (1).ext`).
    /// It can also get its number, or another one, while it is downloaded.
    /// [`JobView::name`] and [`JobView::dest`] always tell the name that
    /// counts.
    pub filename: Option<String>,
    /// Replace the file that has the name in [`AddRequest::filename`]. It
    /// stays as it is until the new one is complete. Off unless it is turned
    /// on, and without a filename, or with one that has to be changed to be
    /// safe, it does nothing.
    ///
    /// This counts for that name alone. A folder stays, and so does the file
    /// another download is making; the job's file is then numbered. A
    /// download made of parts can turn out to need another container than
    /// the name says: then its file gets that extension, the named one stays,
    /// and one that has the new name already stays too. The leave
    /// to replace ends with the core: a job that is finished after a restart
    /// is numbered, too, because nobody has said so again. And it ends when
    /// the job gets another folder ([`CoreHandle::set_folder`]): a file of
    /// that name there is not the one that was meant.
    pub replace: bool,
    /// Add it paused instead of queued.
    pub paused: bool,
    /// The [queue](crate#queues) it goes to. `None` is the main one. One that
    /// isn't there is refused ([`CoreError::NoSuchQueue`]).
    pub queue: Option<QueueId>,
    /// Which format to download when the link is a page with media, in the
    /// selector language of [`allmedia_extract::Selector`]. `None` uses the
    /// default quality ([`settings::Values::default_quality`]). The format
    /// chosen at the first look at the page stays the job's for good.
    pub format: Option<String>,
    /// Read the link and let the user choose before anything is downloaded:
    /// always, never, or [as the user has set it](Ask::AsSet).
    ///
    /// Once the page has been read, the job waits as [`JobState::Paused`]
    /// with [`JobDetails::awaiting_choice`] set and leaves its queue slot to
    /// the next one. [`CoreHandle::choices`] tells what it offers and
    /// [`CoreHandle::choose`] starts it. A selector in
    /// [`AddRequest::format`] is then only what `choices` suggests. A link to
    /// an ordinary file has nothing to choose and downloads at once, and a
    /// media no format of which can be downloaded fails.
    ///
    /// Of a link to several items the user chooses which to download
    /// ([`Choice::Items`]). The jobs for them don't ask again.
    pub ask: Ask,
    /// Make one job for each item when the link leads to several. On unless
    /// it is turned off; then the job fails and its words say how many items
    /// there are ([`FailureKind::Unsupported`]).
    pub expand: bool,
    /// A torrent file that somebody has already. Then `url` counts for
    /// nothing, and the job shows the torrent's magnet link.
    ///
    /// The torrent has its own names for its files, so
    /// [`AddRequest::filename`] counts for nothing, and neither do
    /// `format` and `expand`. The same is so for a magnet link in `url`.
    pub torrent: Option<TorrentFile>,
    /// When the link leads to a torrent file, download the torrent. On unless
    /// it is turned off; then the torrent file itself is downloaded.
    pub open_torrent: bool,
}

impl Default for AddRequest {
    fn default() -> Self {
        Self {
            url: String::new(),
            headers: Vec::new(),
            page: None,
            dir: None,
            filename: None,
            replace: false,
            paused: false,
            queue: None,
            format: None,
            ask: Ask::Never,
            expand: true,
            torrent: None,
            open_torrent: true,
        }
    }
}

/// The downloads that one call of [`CoreHandle::add_many`] has added.
#[derive(Debug)]
#[non_exhaustive]
pub struct Batch {
    /// What [`JobDetails::batch`] says for each of them. No two batches in
    /// the list have the same one, and it is kept across restarts.
    pub number: u64,
    /// One for each request, in their order: the job, or why this one was
    /// not added.
    pub jobs: Vec<Result<JobId, CoreError>>,
    /// Those of them that were there already and waited for the link
    /// ([`CoreHandle::wait_for_fresh_link`]). They go on with it, and keep
    /// what [`JobDetails::batch`] says.
    pub go_on: Vec<JobId>,
}

/// What [`CoreHandle::remove`] has done beside taking the job off the list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Removed {
    /// The file at the place of the download's own, which was to be deleted
    /// and was left: it is not the one that was downloaded, or it has been
    /// changed since. `None` if there was no such file, and if none was to be
    /// deleted.
    pub left: Option<PathBuf>,
}

/// Whether the user chooses what to download of a link
/// ([`AddRequest::ask`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Ask {
    /// No: the format is picked by the selector, and of a list everything is
    /// downloaded.
    #[default]
    Never,
    /// The job waits for a choice, whatever the settings say.
    Always,
    /// As the user has set it ([`settings::Values::ask_quality`]): always,
    /// only for a link to several items, or never.
    ///
    /// The setting counts as it is when the link is read, not when it is
    /// added. So a change of it is for the links too that are still in the
    /// queue; a job that waits already goes on waiting.
    AsSet,
}

/// What the user picked for a job that waits for it
/// ([`CoreHandle::choose`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Choice {
    /// Whatever this selector takes, in the language of
    /// [`allmedia_extract::Selector`].
    Selector(String),
    /// These formats, by [`Format::id`]: one, or a video without sound and
    /// a sound alone, which are joined.
    Formats(Vec<String>),
    /// These items of a list: one job for each, in the order of the list.
    Items {
        /// Their places in [`Playlist::entries`], counted from 0. In any
        /// order; one that is named twice counts once.
        items: Vec<usize>,
        /// The format selector for them. `None` leaves it at
        /// [`AddRequest::format`] or the app's.
        selector: Option<String>,
    },
    /// These files of a torrent.
    Torrent {
        /// Their [`TorrentEntry::index`], in any order.
        files: Vec<usize>,
        /// Where they go, instead of the job's folder: as with
        /// [`CoreHandle::set_folder`].
        folder: Option<PathBuf>,
        /// Download them in their order, for a look at the beginning
        /// meanwhile. This is slower, and less good for the others who
        /// download it.
        sequential: bool,
        /// When it stops sending, as [`TorrentLimits::seeding`]. `None` leaves
        /// that as it is: at the settings, if nobody has said otherwise.
        seed_limit: Option<SeedLimit>,
    },
}

/// Where the files of a choice go ([`CoreHandle::goes_to`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GoesTo {
    /// All of them go to this folder.
    Folder(PathBuf),
    /// Each goes to the folder of its category, and these are several, or it
    /// is not known yet what the file will be. This is the download folder
    /// that they are sorted in.
    Sorted(PathBuf),
    /// To several folders, and not because of their categories alone: some of
    /// the jobs were given a folder of their own, or were added while the
    /// download folder was another one.
    Several,
}

impl AddRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Self::default()
        }
    }

    /// For a torrent file that is on this machine, or in memory.
    pub fn torrent(file: TorrentFile) -> Self {
        Self {
            torrent: Some(file),
            ..Self::default()
        }
    }
}

/// What a UI shows for one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobView {
    pub id: JobId,
    pub url: String,
    /// Filename if known, otherwise the title of the video, otherwise what the
    /// list it is an item of calls it, otherwise something readable from the
    /// URL.
    pub name: String,
    pub dest: Option<PathBuf>,
    pub state: JobState,
    pub total: Option<u64>,
    /// Bytes that are on disk.
    ///
    /// For a job that is paused or has failed it is what the next try goes
    /// on from: more than 0 means that there is progress to speak of, and 0
    /// that a try begins at the start. A failure that costs what was
    /// downloaded sets it to 0, whatever it was: the server has another file
    /// by now ([`FailureKind::FileChanged`]), or the partial file was
    /// deleted or cut short.
    ///
    /// It is 0 too after a try that ended while the folder was not there,
    /// also if the folder went away in the middle of it. But then the job may
    /// not have lost anything: see [`JobDetails::out_of_reach`].
    pub downloaded: u64,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Everything else the core knows about the job.
    pub details: JobDetails,
}

/// What the core knows about a job beyond the basics in [`JobView`]: the
/// media's title, the site, the chosen format, the kind of a failure.
///
/// New facts are added here as fields. The struct cannot be built outside
/// this crate except through [`Default`], so a new field never breaks code
/// that builds a [`JobView`] (tests of a UI, mostly).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobDetails {
    /// The media's title, once an extractor has found it.
    pub title: Option<String>,
    /// Id of the extractor that handled the link, such as `tiktok` or
    /// `generic`. `None` for a link straight to a file.
    pub site: Option<String>,
    /// Host of the job's link, without a leading `www.`.
    pub host: Option<String>,
    /// Host of the page the link was caught on ([`AddRequest::page`]), the
    /// site the user knows it from. Without a leading `www.`.
    pub page_host: Option<String>,
    /// Link to the media's largest thumbnail.
    pub thumbnail: Option<String>,
    /// That thumbnail as a file on this machine, once it has been fetched.
    /// [`CoreEvent::Changed`] tells when it is there. `None` too when it
    /// can't be had: a job never fails or waits because of it.
    ///
    /// The file can go when room is needed for others, and is fetched again
    /// at the next start. So a file that isn't there is no picture.
    pub picture: Option<Picture>,
    /// Length of the media in milliseconds.
    pub duration_ms: Option<u64>,
    /// The chosen format in a few words, such as `1080p mp4`.
    pub format: Option<String>,
    /// The ids of the same, as in [`FormatPick::ids`]: what it is among the
    /// formats that the page offers. Empty while none is chosen.
    pub format_ids: Vec<String>,
    /// The other videos on the page that could not be had, and why: the job
    /// is the only one that is left. On the page of a protected film it can be
    /// the trailer, so this belongs beside the title. As the page was when it
    /// was last read. Empty for an item of a list: what is missing there is in
    /// [`Playlist::left_out`], which was seen when the items were chosen.
    pub left_out: Vec<LeftOut>,
    /// What kind of failure [`JobState::Failed`] is. Cleared when the job
    /// is tried again.
    pub failure: Option<FailureKind>,
    /// What else is known about that failure: a status, what is wrong with
    /// the disk and how much to free on it. Empty for a job that has not
    /// failed.
    pub facts: FailureFacts,
    /// The job has failed because its disk was full
    /// ([`DiskProblem::Full`]), and by now there is room for the rest of it.
    /// It does not start by itself: [`CoreHandle::resume`] works now.
    ///
    /// This is looked at as [`Conditions::disks`] are. It goes back to `false`
    /// if the room is gone again.
    pub has_room: bool,
    /// The job has failed because there is no network
    /// ([`Conditions::no_network`]). It goes on by itself when that is back,
    /// also after a restart, or at the next of the schedule's times if it is
    /// back outside of them. Until then it can be paused, and
    /// [`CoreHandle::resume`] has its server looked at right away.
    pub waits_for_network: bool,
    /// What was saved of the download, in bytes, if the folder it is in was
    /// not there when the last try ended, or its disk was not and has left an
    /// empty one. [`JobView::downloaded`] is 0 then. 0 here: nothing had been
    /// saved, and all that is there is a partial file that nobody can use. The
    /// next try takes its place, so nothing of the job is left lying about.
    ///
    /// Nobody can tell whether the folder was deleted, or is on a disk that
    /// is not connected. When it is back, the next try goes on from what was
    /// in it. Until then every try fails with [`DiskProblem::Away`], and to
    /// start over the job has to be removed and its link added again. Only
    /// where nothing had been saved and the disk is known to be there it
    /// starts over by itself. So this is no progress to promise, and no job
    /// to throw away as one that has nothing.
    pub out_of_reach: Option<u64>,
    /// The job has failed because its link has expired or is refused, or is
    /// paused since, and can go on with another one that somebody gets for it.
    /// `None` for one that needs none, and where fresh links are found by
    /// looking at the job's page again.
    pub fresh_link: Option<FreshLink>,
    /// Which of the [`JobView::downloaded`] bytes are on disk, as they were
    /// last saved; they add up to that number. For a job that is not
    /// running: one that runs tells it anew with each
    /// [`JobProgress::ranges`]. `None` for a stream, whose size is not known
    /// before its end, for a job that has not begun, and for a complete one.
    pub ranges: Option<Arc<[JobRange]>>,
    /// [`JobView::total`] is worked out, and not known: that of a stream is
    /// until all of it is there. As the last try has found it, so `false` for
    /// a job that has not begun.
    pub total_is_estimate: bool,
    /// The size of the chosen format by what the page says, of a picture and
    /// its sound together. For the start of a download that is made of parts:
    /// its [`JobView::total`] is not known before it runs. As the page was
    /// when it was last read, so `None` for a job whose page has not been
    /// read since the start of the app, and where the page says too little.
    pub expected_size: Option<ExpectedSize>,
    /// The bytes that are still to be written before the file is there, as of
    /// what was last saved. For a download that is put together from parts it
    /// is what is missing of them and all that is made of them, for they stay
    /// until the end. `None`: not known, or nothing.
    pub to_write: Option<u64>,
    /// The [queue](crate#queues) it is in. One of [`CoreHandle::queues`], which
    /// says too whether it is stopped.
    pub queue: QueueId,
    /// The job's place among the queued jobs of its queue, 1 for the next to
    /// start there.
    /// `None` for a job that is not waiting in the queue.
    pub queue_position: Option<usize>,
    /// The job's page has been read and the job, which is
    /// [`JobState::Paused`], waits for [`CoreHandle::choose`].
    pub awaiting_choice: bool,
    /// The folder the file is in, or will be. [`CoreHandle::set_folder`]
    /// changes it for a job that has not begun.
    pub folder: Option<PathBuf>,
    /// The job has begun and stays in that folder: [`CoreHandle::set_folder`]
    /// refuses it. What it has on disk is there, or was when the folder could
    /// last be seen.
    pub keeps_folder: bool,
    /// The list this job is an item of.
    pub playlist: Option<PlaylistPlace>,
    /// The number of the links that were added together with this one
    /// ([`CoreHandle::add_many`]). `None` for a link that was added alone. An
    /// item of a list has none, for it was not added: what stood in the
    /// batch was the list.
    pub batch: Option<u64>,
    /// When the download completed, in Unix milliseconds.
    pub completed_at: Option<i64>,
    /// The job, which is [`JobState::Queued`], waits for one of the times at
    /// which the user wants downloads to run
    /// ([`settings::Values::scheduled`]). [`CoreHandle::start_now`] starts it
    /// all the same. Or it is a torrent that is [`JobState::Completed`], and
    /// goes on sending then.
    pub scheduled: bool,
    /// When that time comes, in Unix milliseconds. `None` with `scheduled`:
    /// never, for the user has set no time.
    pub starts_at: Option<i64>,
    /// The name of the job's category as the user's rules are now
    /// ([`settings::Values::categories`]), whatever folder the file is in. By
    /// what is known of the file, so it can change until the download begins.
    /// `None`: none fits, which is [`settings::OTHER`].
    pub category: Option<String>,
    /// The job that has the torrent already, for one that has failed with
    /// [`TorrentProblem::AlreadyInList`].
    pub same_as: Option<JobId>,
    /// How the torrent is doing, if the job is one.
    pub torrent: Option<TorrentFacts>,
}

/// Where a job stands in the list it came from.
///
/// Like [`JobDetails`] it is built elsewhere only through [`Default`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlaylistPlace {
    /// The list's title, if it has one.
    pub title: Option<String>,
    /// The item's place in the list, counted from 0.
    pub index: usize,
    /// How many items the list has, whether or not all were downloaded.
    pub count: usize,
    /// The job the user added, whose place its items took. The items of a
    /// list in a list have the same one.
    pub root: Option<JobId>,
    /// The place in each list on the way down from there: `index` is the
    /// last. Jobs of one `root` stand in this order.
    pub path: Vec<usize>,
}

/// Live numbers for one running job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobProgress {
    pub id: JobId,
    /// 0 with no `connections` and no `ranges` while the server is still to
    /// answer: a job that goes on has what [`JobView::downloaded`] says.
    pub downloaded: u64,
    /// The size; of a stream an estimate until its last piece has come, so
    /// it can move.
    pub total: Option<u64>,
    /// Smoothed bytes per second. 0 while the parts of a finished download
    /// are put together.
    pub speed: u64,
    pub connections: u16,
    pub eta_secs: Option<u64>,
    /// Which bytes are on disk and where more are being written, in the
    /// order of the file. They never overlap and add up to `downloaded`.
    /// There are 64 at the most: of more, the smallest gaps are closed.
    ///
    /// The list is shared, and the same as in the event before while nothing
    /// has changed. `None` for a stream, and for a file of unknown size.
    pub ranges: Option<Arc<[JobRange]>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CoreEvent {
    Added(JobView),
    /// State, name, size, destination or details changed.
    Changed(JobView),
    Removed(JobId),
    /// Batched progress for every running job.
    Progress(Vec<JobProgress>),
    /// The settings have changed, whoever changed them. All of them as they
    /// are now.
    Settings(Arc<Settings>),
    /// A queue was added, changed, deleted, stopped or started. All of them as
    /// they are now, as [`CoreHandle::queues`] tells them. That a download is
    /// in another one is a [`CoreEvent::Changed`].
    Queues(Arc<[Queue]>),
    /// Something has changed that is not about one download, such as the
    /// room on a disk. All of it as it is now.
    Conditions(Arc<Conditions>),
    /// A download has completed, right after the [`CoreEvent::Changed`] that
    /// says so. Sent once for each, and not for one that was complete when
    /// the core started.
    Finished {
        id: JobId,
        /// Where its file is. Of a torrent with several, their folder.
        file: PathBuf,
        /// What the user wants done with it ([`settings::Values::when_done`]).
        /// That is for the app to do.
        then: settings::WhenDone,
    },
    /// A download has completed or failed, and now there is nothing left to
    /// do: none runs, waits in the queue or for its time, for the network
    /// ([`JobDetails::waits_for_network`]), or for a choice. Those that the
    /// user paused don't count, nor those that wait in a stopped queue. But
    /// pausing or removing the last one, or stopping its queue, is no such
    /// moment.
    ///
    /// Sent once, with what the user wants done then
    /// ([`settings::Values::when_all_done`]), which is for the app to do. It
    /// asks first, and [`CoreEvent::MoreToDo`] takes the question back.
    AllFinished(settings::WhenAllDone),
    /// After [`CoreEvent::AllFinished`]: a download was added, resumed or
    /// started again.
    MoreToDo,
}

pub(crate) enum Command {
    Add(Adds),
    WaitForFreshLink(JobId, oneshot::Sender<Result<String, CoreError>>),
    UseLink(JobId, String, oneshot::Sender<Result<(), CoreError>>),
    Pause(JobId, oneshot::Sender<Result<(), CoreError>>),
    Resume(JobId, oneshot::Sender<Result<(), CoreError>>),
    StartNow(JobId, oneshot::Sender<Result<(), CoreError>>),
    Remove {
        id: JobId,
        delete_files: bool,
        reply: oneshot::Sender<Result<Removed, CoreError>>,
    },
    List(oneshot::Sender<Vec<JobView>>),
    Conditions(oneshot::Sender<Arc<Conditions>>),
    Inspect {
        url: String,
        headers: Vec<(String, String)>,
        reply: oneshot::Sender<Result<Inspection, CoreError>>,
    },
    Picture {
        link: String,
        page: String,
        reply: oneshot::Sender<Result<Option<Picture>, CoreError>>,
    },
    Choices(JobId, oneshot::Sender<Result<Inspection, CoreError>>),
    Offers(
        JobId,
        Vec<Quality>,
        oneshot::Sender<Result<Offers, CoreError>>,
    ),
    Choose(JobId, Choice, oneshot::Sender<Result<(), CoreError>>),
    GoesTo(
        Vec<(JobId, Choice)>,
        oneshot::Sender<Result<GoesTo, CoreError>>,
    ),
    GiveUp(JobId, Box<Failure>, oneshot::Sender<Result<(), CoreError>>),
    SetFolder(JobId, PathBuf, oneshot::Sender<Result<(), CoreError>>),
    WaitsForFolder(JobId, oneshot::Sender<Result<bool, CoreError>>),
    Ffmpeg(bool, oneshot::Sender<Ffmpeg>),
    Settings(oneshot::Sender<Arc<Settings>>),
    ChangeSetting(Change, oneshot::Sender<Result<(), CoreError>>),
    SetSpeedLimit(u64, oneshot::Sender<Result<(), CoreError>>),
    PauseAll(oneshot::Sender<Result<(), CoreError>>),
    ResumeAll(oneshot::Sender<Result<(), CoreError>>),
    Queue(QueueCommand),
    Torrent(TorrentCommand),
    StandStill(oneshot::Sender<Result<(), CoreError>>),
    GoOn(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<Result<(), CoreError>>),
}

/// Starts the core.
#[derive(Debug)]
pub struct Core;

impl Core {
    /// Starts the core on its own runtime threads. Use this from apps whose
    /// UI has its own event loop (gpui). The runtime stops when the last
    /// [`CoreHandle`] is dropped.
    pub fn start(config: CoreConfig) -> Result<CoreHandle, CoreError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("allmedia-core")
            .enable_all()
            .build()
            .map_err(|e| CoreError::Io(e.to_string()))?;
        let mut handle = runtime.block_on(Self::spawn(config))?;
        handle.runtime = Some(Arc::new(RuntimeGuard(Mutex::new(Some(runtime)))));
        Ok(handle)
    }

    /// Starts the core inside the current tokio runtime.
    pub async fn spawn(config: CoreConfig) -> Result<CoreHandle, CoreError> {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(4096);
        let actor = actor::Actor::load(config, events.clone()).await?;
        let closing = actor.closing();
        let sites = actor.sites();
        let cookies = actor.cookies();
        tokio::spawn(actor.run(cmd_rx));
        Ok(CoreHandle {
            tx: cmd_tx,
            events,
            closing,
            sites,
            cookies,
            timer: tokio::runtime::Handle::current(),
            runtime: None,
        })
    }
}

/// Owns the core's runtime; shuts it down without blocking when dropped.
#[derive(Debug)]
struct RuntimeGuard(Mutex<Option<Runtime>>);

impl Drop for RuntimeGuard {
    fn drop(&mut self) {
        let runtime = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(rt) = runtime {
            rt.shutdown_background();
        }
    }
}

/// The app's remote control for the core. Cheap to clone.
#[derive(Debug, Clone)]
pub struct CoreHandle {
    tx: mpsc::UnboundedSender<Command>,
    events: broadcast::Sender<CoreEvent>,
    /// Raised by the first call of [`CoreHandle::shutdown`], for the actor
    /// may be busy at that moment.
    closing: watch::Sender<bool>,
    sites: live::Sites,
    cookies: cookies::Cookies,
    /// Where the core runs: a UI may ask from a thread without a timer.
    timer: tokio::runtime::Handle,
    runtime: Option<Arc<RuntimeGuard>>,
}

/// How long an answer may take once the core is being shut down. It writes
/// what is unsaved then, and hears nothing while the disk or another program
/// makes it wait.
const LAST_ANSWER: Duration = Duration::from_millis(500);

/// Every call but the first [`CoreHandle::shutdown`] ends promptly once that
/// has been called, with [`CoreError::Shutdown`] if there is no answer. What
/// was asked for right before may be done all the same.
impl CoreHandle {
    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.events.subscribe()
    }

    async fn ask<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, CoreError> {
        let answer = self.send(make)?;
        self.answer(answer, self.no_answer()).await
    }

    /// Waits for the answer to a command until `too_late`, or until the core
    /// has ended.
    ///
    /// That the sender of the answer is dropped is not enough to tell the
    /// end by. A command that is sent at the very moment the core ends can
    /// get into the queue after that was emptied for the last time, and there
    /// it stays, with the sender, for as long as anybody has a handle.
    async fn answer<T>(
        &self,
        mut answer: oneshot::Receiver<T>,
        too_late: impl Future<Output = ()>,
    ) -> Result<T, CoreError> {
        tokio::select! {
            biased;
            answer = &mut answer => return answer.map_err(|_| CoreError::Shutdown),
            () = self.tx.closed() => {}
            () = too_late => {}
        }
        // Nobody sends one any more: what outlives the core, the looks at
        // links, gives up when it begins to end. But one may have come since
        // it was looked for above.
        answer.try_recv().map_err(|_| CoreError::Shutdown)
    }

    fn send<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<oneshot::Receiver<T>, CoreError> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(make(tx)).map_err(|_| CoreError::Shutdown)?;
        Ok(rx)
    }

    /// Ends a while after the core has begun to shut down.
    async fn no_answer(&self) {
        raised(&mut self.closing.subscribe()).await;
        // It ends at once where the runtime is gone.
        let _ = (self.timer)
            .spawn(async { tokio::time::sleep(LAST_ANSWER).await })
            .await;
    }

    /// Adds a download. It starts when a queue slot is free.
    ///
    /// Fails with [`CoreError::UnsupportedLink`] for an FTP link, with
    /// [`CoreError::InvalidUrl`] for anything else that isn't an `http`,
    /// `https` or `magnet` link, and with [`CoreError::InvalidFormat`] for a
    /// selector in [`AddRequest::format`] that doesn't parse.
    ///
    /// A torrent that is in the list already is refused with
    /// [`CoreError::SameTorrent`], and a torrent file that can't be read with
    /// [`CoreError::Failed`] ([`TorrentProblem::Unreadable`]).
    pub async fn add(&self, request: AddRequest) -> Result<JobId, CoreError> {
        Ok(self.add_or_go_on(request).await?.id)
    }

    /// Like [`CoreHandle::add`], and tells whether the link was for a download
    /// that waited for it ([`CoreHandle::wait_for_fresh_link`]). That one goes
    /// on with it then, and no other is added.
    pub async fn add_or_go_on(&self, request: AddRequest) -> Result<Added, CoreError> {
        let read = self.read(vec![request]).await?.pop();
        let adding = Box::new(read.ok_or(CoreError::Shutdown)?);
        self.ask(|r| Command::Add(Adds::One(adding, r))).await?
    }

    /// Asks for a fresh link for a download whose own has expired or is
    /// refused ([`JobDetails::fresh_link`]). The answer is the link of the page
    /// that the old one was caught on. It is for the app to open it in the
    /// browser, where the user gets the file again.
    ///
    /// Until [`FreshLink::is_awaited`] ends, a link that is added and comes
    /// from that page, whoever adds it, is first compared with the file of this
    /// job. If it leads to the same one, the job goes on from where it was with
    /// the new link and its headers. Otherwise it is an ordinary download, and
    /// the job goes on waiting. So the answer to an `add` can take some seconds
    /// then.
    ///
    /// A file is the same if its server says the same size and the same ETag or
    /// date. Where it says neither, the name has to be the same, and so have
    /// some of the bytes that are on disk already. A media has to have the
    /// job's format. A stream has no size: it is the same if it isn't known to
    /// be longer or shorter, and has the pieces that are on disk already, some
    /// of which are compared. If there are none, it has to come from the very
    /// page that was opened.
    ///
    /// [`CoreError::NotAllowed`] for a job that needs none, that finds its
    /// links by itself, or whose page nobody knows.
    pub async fn wait_for_fresh_link(&self, id: JobId) -> Result<String, CoreError> {
        self.ask(|r| Command::WaitForFreshLink(id, r)).await?
    }

    /// Goes on with a link that the user has for a download whose own has
    /// expired or is refused. It has to lead to the same file, or to the same
    /// stream, by what [`CoreHandle::wait_for_fresh_link`] says of both: else
    /// this fails with [`CoreError::AnotherFile`], and with
    /// [`CoreError::Failed`] if it leads to nothing. The download is as it was
    /// then. If nothing of it is on disk that could be compared, a link is taken
    /// that nothing speaks against.
    ///
    /// The headers of the old link go with the new one if it has the same
    /// origin (scheme, host and port).
    pub async fn use_link(&self, id: JobId, link: &str) -> Result<(), CoreError> {
        let link = link.to_owned();
        self.ask(|r| Command::UseLink(id, link, r)).await?
    }

    /// Reads the torrent files among them, without the core.
    async fn read(&self, requests: Vec<AddRequest>) -> Result<Vec<Adding>, CoreError> {
        tokio::select! {
            biased;
            read = Adding::all(requests, &self.timer) => read.ok_or(CoreError::Shutdown),
            () = self.no_answer() => Err(CoreError::Shutdown),
        }
    }

    /// Adds links that belong together, such as those pasted in one go. They
    /// are in the list in this order, and none starts before all are added.
    /// A window can tell by [`JobDetails::batch`] whether all of them have
    /// been read, before it asks about them together.
    ///
    /// One that [`CoreHandle::add`] would refuse doesn't keep the others
    /// from being added: [`Batch::jobs`] says what became of each.
    pub async fn add_many(&self, requests: Vec<AddRequest>) -> Result<Batch, CoreError> {
        let read = self.read(requests).await?;
        self.ask(|r| Command::Add(Adds::Many(read, r))).await
    }

    /// Pauses a job. A torrent that is complete stops sending, and stays
    /// [`JobState::Completed`]. Returns once the download has been told; its state
    /// becomes [`JobState::Paused`] when it has written what it holds.
    pub async fn pause(&self, id: JobId) -> Result<(), CoreError> {
        self.ask(|r| Command::Pause(id, r)).await?
    }

    /// Re-queues a paused or failed job. A pause that has not come through
    /// yet is taken back: the job goes on, or stops and is queued again.
    ///
    /// A job that waits for a choice is not started by this
    /// ([`CoreError::NotAllowed`]): it needs [`CoreHandle::choose`].
    ///
    /// A torrent that is complete sends again. If it has reached a limit
    /// ([`TorrentFacts::seeding_end`]), that one doesn't count for it any
    /// more: it is off in [`TorrentLimits::seeding`]. One that is higher than
    /// what it has sent by now still counts.
    pub async fn resume(&self, id: JobId) -> Result<(), CoreError> {
        self.ask(|r| Command::Resume(id, r)).await?
    }

    /// Starts a job right away: outside of the times for downloads
    /// ([`JobDetails::scheduled`]), when its queue is stopped, and also when as
    /// many run there already as are to run at once. It goes on to its end,
    /// whatever time it is by then, after a failure and a restart too, unless it
    /// is paused. After that it goes by the times and by its queue like the
    /// others.
    ///
    /// The items of a list that is started like this don't go by the times
    /// either. But each waits for its turn, for a list can be long: no more
    /// of them start than are to run at once, and none in a stopped queue.
    ///
    /// A job that is paused or has failed is resumed with this. One that runs
    /// is not stopped any more when the time is over.
    /// [`CoreError::NotAllowed`] for one that is complete or waits for a
    /// choice.
    ///
    /// A torrent goes by the times again when it is complete, and stops
    /// sending outside of them. With this it sends all the same, until it is
    /// paused or has given enough.
    pub async fn start_now(&self, id: JobId) -> Result<(), CoreError> {
        self.ask(|r| Command::StartNow(id, r)).await?
    }

    /// Removes a job from the list, and what there is of an unfinished
    /// download from the disk. With `delete_files`, a finished file is
    /// deleted too.
    ///
    /// Only the file that was downloaded is deleted, never one that has its
    /// name by now or that somebody has written to since. Such a file stays,
    /// and [`Removed::left`] names it. A job that was completed by a version
    /// of the app that kept no more than the size is judged by that.
    ///
    /// Of a torrent the same holds for each of its files, and the folders that
    /// are empty without them go too. A file that was there before the torrent
    /// had it stays. So does one that was complete once, unless `delete_files`
    /// is set.
    ///
    /// A download that runs stops first, and what it has written goes after
    /// this has returned. For a torrent that does not run, or is complete and
    /// its files are to be deleted, this waits until they are dealt with:
    /// before that nobody knows which one stays. That can take a few seconds,
    /// or longer if a large file has changed and has to be read. The job leaves
    /// the list at once all the same, and nothing else waits for it.
    pub async fn remove(&self, id: JobId, delete_files: bool) -> Result<Removed, CoreError> {
        self.ask(|reply| Command::Remove {
            id,
            delete_files,
            reply,
        })
        .await?
    }

    /// All jobs in queue order.
    pub async fn list(&self) -> Result<Vec<JobView>, CoreError> {
        self.ask(Command::List).await
    }

    /// What is not about one download but about all of them, such as how much
    /// room there is on the disks.
    ///
    /// Each change is told once with [`CoreEvent::Conditions`]. The core looks
    /// at the disks about every 10 seconds, and right after a download has
    /// ended or a folder has changed, for as long as somebody has
    /// [subscribed](CoreHandle::subscribe) or a download runs. Otherwise
    /// nothing is looked at, and this is how it was last. Before the first
    /// look, which comes right after subscribing, nothing is known.
    pub async fn conditions(&self) -> Result<Arc<Conditions>, CoreError> {
        self.ask(Command::Conditions).await
    }

    /// What is behind a link, without adding a download: the media on a
    /// page with its formats and the one a download would take, a file a
    /// site shares, a list of items, or an ordinary file as its server
    /// describes it.
    ///
    /// Nothing is added to the list and no event is sent. A link that
    /// can't be looked at fails with [`CoreError::Failed`], which carries
    /// the same kind and words a download of it would fail with. A shutdown
    /// ends the look with [`CoreError::Shutdown`].
    pub async fn inspect(&self, url: &str) -> Result<Inspection, CoreError> {
        self.inspect_with(url, Vec::new()).await
    }

    /// Like [`CoreHandle::inspect`], for a link that came with headers of
    /// its own. They are used as [`AddRequest::headers`] are.
    pub async fn inspect_with(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
    ) -> Result<Inspection, CoreError> {
        let url = url.to_owned();
        self.ask(|reply| Command::Inspect {
            url,
            headers,
            reply,
        })
        .await?
    }

    /// The small picture at `link`, which was found on `page`, as a file on
    /// this machine: for a media that [`CoreHandle::inspect`] has found, or
    /// an item of a list ([`MediaInfo::best_thumbnail`]). A job has its own
    /// in [`JobDetails::picture`].
    ///
    /// It is fetched if it isn't here yet. If a job in the list has the link
    /// `page`, its headers are used as they are for its own picture, which is
    /// for the origin of the page alone. A page on the internet can't have
    /// anything fetched from this machine or the user's own network.
    ///
    /// `None`: there is no picture that can be used, or this core keeps none
    /// ([`CoreConfig::pictures`]). [`CoreError::Failed`]: its server was not
    /// reached, or the picture can't be saved, and a later call can work.
    pub async fn picture(&self, link: &str, page: &str) -> Result<Option<Picture>, CoreError> {
        let (link, page) = (link.to_owned(), page.to_owned());
        self.ask(|reply| Command::Picture { link, page, reply })
            .await?
    }

    /// What a job that waits for a choice ([`JobDetails::awaiting_choice`])
    /// offers. [`CoreError::NotAllowed`] for any other job.
    ///
    /// This is what the job's page told when it was read. After a restart,
    /// or when that is more than 5 minutes ago, the page is read again,
    /// which can take as long and fail as [`CoreHandle::inspect`] does.
    ///
    /// If it fails, there is nothing to choose from, and the job fails like
    /// every other whose page can't be read: when this answers with
    /// [`CoreError::Failed`], the job is [`JobState::Failed`] for the same
    /// reason. [`CoreHandle::resume`] has the page read again, and the job
    /// asks again.
    pub async fn choices(&self, id: JobId) -> Result<Inspection, CoreError> {
        self.ask(|r| Command::Choices(id, r)).await?
    }

    /// The same as [`CoreHandle::choices`], with what a window needs to know
    /// before the user chooses: what each of these qualities would take, and
    /// of every format whether it can be downloaded here, and why not.
    ///
    /// [`CoreHandle::choose`] judges by the same: it takes what this says can
    /// be had, and refuses with the same failure what this says can't. To
    /// offer sound and nothing else, ask about [`Quality::Selector`] with
    /// `ba`: [`Quality::Audio`] takes a whole video where no sound is offered
    /// on its own.
    ///
    /// The playlists of streams are read for this, as far as needed. A DASH
    /// manifest tells about all of its tracks. Where a few HLS playlists tell
    /// the same, the rest are taken to be like them if that means that they
    /// can be downloaded; what a quality takes, and what is said to be out of
    /// the question, has been read itself. So the first answer can take
    /// longer than that of `choices`, most of all without ffmpeg.
    ///
    /// A stream whose playlist can't be fetched, whether its server answers
    /// with an error, breaks off or doesn't answer, is a failure for now. It
    /// is tried again the next time this is called, after the others. It
    /// doesn't stand in the way of what another quality takes: that is read
    /// all the same, so with a server that is down each quality can cost the
    /// wait for an answer. A server that fails again and again isn't asked for
    /// the rest of its formats that no quality takes: they have the same
    /// failure, and come first the next time.
    ///
    /// The exception is a server that answers 429 (too many requests). It is
    /// asked for nothing more at this call, and everything of it that has not
    /// been read by then has that failure, also what a quality takes.
    ///
    /// If there was no ffmpeg, it is looked for again: it can have been
    /// installed since.
    ///
    /// Fails as `choices` does, and with [`CoreError::InvalidFormat`] for a
    /// [`Quality::Selector`] that doesn't parse.
    pub async fn offers(&self, id: JobId, qualities: Vec<Quality>) -> Result<Offers, CoreError> {
        self.ask(|r| Command::Offers(id, qualities, r)).await?
    }

    /// Takes the user's choice for a job that waits for one and puts the job
    /// in the queue. Once the download has begun, the choice stays with the
    /// job for good.
    ///
    /// Where [`CoreHandle::choices`] answers with a list, the choice is
    /// [`Choice::Items`], and jobs for these items take the place of this
    /// one.
    ///
    /// The job goes on waiting when the choice is refused:
    ///
    /// - [`CoreError::InvalidFormat`]: the selector doesn't parse, the job
    ///   has no format with that id, or two ids are not a video without
    ///   sound and a sound.
    /// - [`CoreError::InvalidItems`]: no item is chosen, or one that the list
    ///   doesn't have.
    /// - [`CoreError::TooManyItems`]: more items than one link may become
    ///   downloads.
    /// - [`CoreError::NotAllowed`]: items were chosen of a single media, or
    ///   a format of a list.
    /// - [`CoreError::Failed`]: nothing the page offered fits the selector,
    ///   or the formats can't be downloaded or joined here.
    ///
    /// That is checked against what the page told last. When that isn't in
    /// memory (after a restart, until [`CoreHandle::choices`] has answered,
    /// or while it is reading the page again), any format and any selector
    /// that parses is taken. If the page then doesn't have it, the job fails
    /// and says so, and a [`CoreHandle::resume`] reads the page and waits
    /// for a new choice. Items are checked against the length the list had,
    /// and a list of another length is asked about again in the same way.
    ///
    /// A job that doesn't wait is [`CoreError::NotAllowed`].
    pub async fn choose(&self, id: JobId, choice: Choice) -> Result<(), CoreError> {
        self.ask(|r| Command::Choose(id, choice, r)).await?
    }

    /// Which folder the files of these jobs go to if this is chosen for them,
    /// with the user's categories as they are now. The folder of a job that
    /// waits for a choice ([`JobDetails::folder`]) goes by what its link
    /// looks like, and a video and its sound alone can belong to two
    /// categories.
    ///
    /// For the time before [`CoreHandle::choose`]: nothing is changed, and no
    /// server is asked. While [`CoreHandle::offers`] is at work, the answer
    /// goes by what was known before, so ask again after it. A choice that
    /// can't be had is answered as one that nothing is known of.
    ///
    /// A job that waits for nothing goes to the folder it has, and so does
    /// one whose folder the user has named ([`AddRequest::dir`],
    /// [`CoreHandle::set_folder`]).
    ///
    /// Only the server knows the name that a file has in the end. Where it
    /// says that the file is of another kind than the page did, that counts.
    pub async fn goes_to(&self, choices: Vec<(JobId, Choice)>) -> Result<GoesTo, CoreError> {
        self.ask(|r| Command::GoesTo(choices, r)).await?
    }

    /// Ends the wait of a job that waits for a choice nobody can make: the
    /// page has nothing that could be downloaded, or the link leads to
    /// something else by now. The job becomes [`JobState::Failed`] with the
    /// words, the kind and the facts of `why`, which can be those that
    /// [`CoreHandle::choose`] refused a choice with. It stays so after a
    /// restart, and is like any other that has failed:
    /// [`CoreHandle::resume`] has the page read again, and the job asks again.
    ///
    /// Not needed where [`CoreHandle::choices`] fails: the job has failed
    /// then. [`CoreError::NotAllowed`] for a job that doesn't wait.
    pub async fn give_up(&self, id: JobId, why: Failure) -> Result<(), CoreError> {
        self.ask(|r| Command::GiveUp(id, Box::new(why), r)).await?
    }

    /// Has the file of a job go to another folder, which is made if it is not
    /// there. Of a list that waits for a choice it is the folder for all of
    /// its items. When this returns, it is saved, and told with
    /// [`CoreEvent::Changed`] ([`JobDetails::folder`]).
    ///
    /// Only for a job that has not begun to write: one that waits for a
    /// choice or in the queue, is still being read, or was paused or has
    /// failed with nothing on disk. Any other is refused with
    /// [`CoreError::NotAllowed`], and neither its file nor its parts move.
    /// [`CoreError::InvalidFolder`]: `folder` is not a whole path.
    ///
    /// The name is looked for anew in the other folder: a number the file had
    /// because its name was taken (`x (1).ext`) goes, and it gets one if the
    /// name is taken there. That is so for a job with
    /// [`AddRequest::replace`] too: the leave to replace a file was for the
    /// old folder and ends with this, also if the job comes back to it.
    pub async fn set_folder(&self, id: JobId, folder: impl Into<PathBuf>) -> Result<(), CoreError> {
        let folder = folder.into();
        self.ask(|r| Command::SetFolder(id, folder, r)).await?
    }

    /// Whether a try of this job would fail with [`DiskProblem::Away`] now,
    /// because what it has is in a folder that is gone, or has another one in
    /// its place. This looks at the disk and asks no server. A complete job
    /// waits for nothing.
    pub async fn waits_for_folder(&self, id: JobId) -> Result<bool, CoreError> {
        self.ask(|r| Command::WaitsForFolder(id, r)).await?
    }

    /// Everything about one torrent: its files, how far they are, who is
    /// connected and what the trackers say. For a window that shows them now;
    /// what a row of the list needs is in [`JobDetails::torrent`].
    ///
    /// While it isn't known what is in it, the files are missing.
    /// [`CoreError::NotAllowed`]: the job is no torrent.
    pub async fn torrent(&self, id: JobId) -> Result<TorrentDetails, CoreError> {
        self.ask(|r| Command::Torrent(TorrentCommand::Details(id, r)))
            .await?
    }

    /// Changes how much files of a torrent are wanted, by their
    /// [`TorrentEntry::index`]. Those that are not named stay as they are, and
    /// what was downloaded of a file that is not wanted any more stays on
    /// disk. This also works while it runs.
    ///
    /// If it was complete and one more file is wanted, it goes back into the
    /// queue, and sends again when it has that.
    ///
    /// A file that is at the place of one that is wanted now, and that the
    /// torrent has not made, is never written over. If it is certainly the
    /// right one it is taken as it is. If not, this fails with
    /// [`CoreError::Failed`] and nothing changes. The same holds if it was
    /// complete and somebody has changed one of its files since: with one more
    /// file wanted, that would be downloaded again.
    ///
    /// [`CoreError::InvalidItems`]: the torrent has no such file, or none
    /// would be left that is wanted. [`CoreError::NotAllowed`]: the job is no
    /// torrent, or waits for [`CoreHandle::choose`], or it isn't known yet
    /// what is in it.
    pub async fn set_files(
        &self,
        id: JobId,
        files: Vec<(usize, FilePriority)>,
    ) -> Result<(), CoreError> {
        self.ask(|r| Command::Torrent(TorrentCommand::SetFiles(id, files, r)))
            .await?
    }

    /// Whether a torrent downloads its pieces in the order of its files.
    pub async fn set_sequential(&self, id: JobId, is_sequential: bool) -> Result<(), CoreError> {
        self.ask(|r| Command::Torrent(TorrentCommand::SetSequential(id, is_sequential, r)))
            .await?
    }

    /// Gives a torrent limits of its own, or with `None` in their place those
    /// of the settings again. All three are set. This counts at once, also
    /// while it runs, and is saved with the job.
    ///
    /// A speed limit counts beside the general one, so the smaller of the two
    /// is what is seen, and what this torrent leaves of the general one is for
    /// the others. A seeding limit takes the place of the general one. A
    /// torrent that sends and has reached it ends; one that has ended stays
    /// so with a higher limit too, until [`CoreHandle::resume`].
    ///
    /// [`CoreError::NotAllowed`]: the job is no torrent.
    /// [`CoreError::InvalidSetting`]: a limit is out of the range that the
    /// settings have for it. Nothing has changed then.
    pub async fn set_torrent_limits(
        &self,
        id: JobId,
        limits: TorrentLimits,
    ) -> Result<(), CoreError> {
        self.ask(|r| Command::Torrent(TorrentCommand::SetLimits(id, limits, r)))
            .await?
    }

    /// Ends the sending of a torrent that is complete, for good or until
    /// [`CoreHandle::resume`]. [`CoreError::NotAllowed`] if it isn't complete,
    /// or has ended already.
    pub async fn stop_seeding(&self, id: JobId) -> Result<(), CoreError> {
        self.ask(|r| Command::Torrent(TorrentCommand::StopSeeding(id, r)))
            .await?
    }

    /// The settings as they are saved. What the app gave in its
    /// [`CoreConfig`] counts instead of them and is not among them.
    pub async fn settings(&self) -> Result<Arc<Settings>, CoreError> {
        self.ask(Command::Settings).await
    }

    /// Changes one setting. When this returns, the change is saved and counts;
    /// everybody who listens is told with [`CoreEvent::Settings`]. A change to
    /// what the setting is already is no news.
    ///
    /// These count at once:
    ///
    /// - the speed limit, and how many downloads run at the same time. When
    ///   it becomes less, the ones that run go on and no new one starts,
    /// - the download folder, the connections and the default quality, for
    ///   downloads that are added or read from now on. The core opens no
    ///   more connections to one server, for all downloads together, than
    ///   [`NetConfig::max_connections_per_host`] or the connections that are
    ///   set, whichever is more. That counts for the running ones too: when it
    ///   becomes less, as their connections end,
    /// - the path of ffmpeg, for every download that starts from now on.
    ///   Nothing starts by itself because of it: one that has failed without
    ///   ffmpeg ([`FailureKind::NeedsFfmpeg`]) can be resumed,
    /// - the schedule. Downloads that are outside of its times now are paused
    ///   and wait, and those that waited and are within them start. So does
    ///   everything that waited when it is switched off,
    /// - the categories. Downloads that have no file yet go to the folders of
    ///   the new ones; a file that was begun or is complete stays where it is,
    /// - the command after a download, and what is told to the app with
    ///   [`CoreEvent::Finished`] and [`CoreEvent::AllFinished`],
    /// - the upload limit and the upload slots, for torrents that run too,
    /// - when torrents stop sending, but for those that have a limit of their
    ///   own ([`CoreHandle::set_torrent_limits`]).
    ///
    /// The port for torrents and the search for peers without a tracker
    /// ([`settings::Values::find_peers`]) count from the first torrent that
    /// runs, and until the core stops. So a change of them after that is for
    /// the next start.
    ///
    /// The others are kept for the app that asks for them.
    ///
    /// Fails with [`CoreError::InvalidSetting`] for a value the setting can't
    /// have, with [`CoreError::InvalidFormat`] for a [`Quality::Selector`]
    /// that doesn't parse, and with [`CoreError::Store`] if it can't be saved.
    /// Then nothing has changed.
    pub async fn change_setting(&self, change: Change) -> Result<(), CoreError> {
        self.ask(|r| Command::ChangeSetting(change, r)).await?
    }

    /// Which ffmpeg is used, and what was found that is none. If it is being
    /// looked for right now, after a start or a [`Change::Ffmpeg`], this waits
    /// for that.
    ///
    /// `look_again` looks anew: the user may have installed one since. As
    /// after a change of the setting nothing starts by itself, and what has
    /// failed without ffmpeg ([`FailureKind::NeedsFfmpeg`]) can be resumed.
    ///
    /// Of backends that the app has given itself ([`CoreConfig::media`])
    /// nothing is known here.
    pub async fn ffmpeg(&self, look_again: bool) -> Result<Ffmpeg, CoreError> {
        self.ask(|r| Command::Ffmpeg(look_again, r)).await
    }

    /// Sets the speed limit for all downloads together, in bytes per second.
    /// 0 turns it off and keeps its number.
    ///
    /// This is a [`Change::LimitDownload`]: the settings count in KB/s, so
    /// the number is rounded to one of these.
    pub async fn set_speed_limit(&self, bytes_per_sec: u64) -> Result<(), CoreError> {
        self.ask(|r| Command::SetSpeedLimit(bytes_per_sec, r))
            .await?
    }

    /// Sets how many downloads of the main queue run at the same time. This is a
    /// [`Change::DownloadsAtOnce`]; a number out of its range
    /// ([`settings::DOWNLOADS_AT_ONCE`]) becomes the nearest within.
    pub async fn set_max_active(&self, n: usize) -> Result<(), CoreError> {
        self.change_setting(preferences::at_once(n)).await
    }

    /// Pauses every download that is waiting or under way, whatever queue it is
    /// in, and every torrent that sends.
    ///
    /// If some of them refuse, the others are paused all the same and the
    /// call fails with [`CoreError::SomeRefused`], which says how many.
    pub async fn pause_all(&self) -> Result<(), CoreError> {
        self.ask(Command::PauseAll).await?
    }

    /// Puts every paused download back in its queue, but for those that wait
    /// for a choice ([`JobDetails::awaiting_choice`]). A stopped queue stays
    /// stopped, and they wait there. Like [`CoreHandle::pause_all`], it fails
    /// with [`CoreError::SomeRefused`] when some of them could not be resumed.
    pub async fn resume_all(&self) -> Result<(), CoreError> {
        self.ask(Command::ResumeAll).await?
    }

    /// Stops everything that runs, with its progress, and starts nothing until
    /// [`CoreHandle::go_on`]. Answers when all of it has stopped and is saved.
    ///
    /// For an app that is about to do something in which it may end, such as
    /// putting a new version in its place. Nobody has paused anything: what ran
    /// waits in its queue, and goes on with `go_on`, or by itself when the app
    /// is started the next time.
    ///
    /// Like [`CoreHandle::shutdown`] it waits 5 seconds for what does not stop,
    /// and not longer: that is no error, for the download ends with the app and
    /// has been saved. [`CoreError::NotSaved`]: something can't be saved even
    /// now, and would be lost. It stands still then as well.
    pub async fn stand_still(&self) -> Result<(), CoreError> {
        let stopped = self.ask(Command::StandStill);
        (tokio::time::timeout(actor::SHUTDOWN_GRACE, stopped).await).unwrap_or(Ok(Ok(())))?
    }

    /// Takes [`CoreHandle::stand_still`] back: what may run, runs again.
    pub async fn go_on(&self) -> Result<(), CoreError> {
        self.ask(Command::GoOn).await
    }

    /// What `link` leads to, as far as its text tells: at once, and nobody is
    /// asked for it. `None` if it is no link that can be downloaded, which
    /// [`CoreHandle::add`] refuses.
    pub fn link_kind(&self, link: &str) -> Option<LinkKind> {
        link_kind::of(link, &self.sites)
    }

    /// Which repairs for site extractors are in use, and when newer ones were
    /// last looked for. Nothing of either without [`CoreConfig::live_fixes`].
    pub fn live_fixes(&self) -> LiveStatus {
        self.sites.status()
    }

    /// The server that turned the latest request away because there are too
    /// many, and when it is asked again. It says what a job waits for that gets
    /// nothing, where there is one at a time: any other answer, to whomever,
    /// takes it back. `None` while anything is being received, and when the
    /// server asked for a wait that is too long to sit out.
    pub fn limited(&self) -> Option<Limiting> {
        self.sites.limited()
    }

    /// Pauses running downloads, saves their progress and stops the core.
    /// Call before the app quits so nothing is lost.
    ///
    /// Downloads get 5 seconds to stop. What could not be saved earlier, on
    /// a full disk for example, is tried once more. If a download takes
    /// longer or something can't be saved even now, the core stops all the
    /// same and this answers [`CoreError::NotSaved`]: at the next start some
    /// downloads may be as they were before their last change.
    /// [`CoreError::Shutdown`]: the core had stopped before.
    ///
    /// Only the first call waits for as long as that takes. One that is made
    /// while the core is stopping has the same answer if it comes soon, and
    /// else [`CoreError::Shutdown`], which does not say that all is saved.
    pub async fn shutdown(&self) -> Result<(), CoreError> {
        if self.closing.send_replace(true) {
            return self.ask(Command::Shutdown).await?;
        }
        let answer = self.send(Command::Shutdown)?;
        self.answer(answer, std::future::pending()).await?
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::pin::pin;

    use allmedia_extract::ExtractCx;

    use super::*;
    use crate::live::Sites;

    /// A handle to a core that is this queue and nothing else.
    fn handle() -> (CoreHandle, mpsc::UnboundedReceiver<Command>) {
        let (tx, queue) = mpsc::unbounded_channel();
        let net = allmedia_net::Net::new(&NetConfig::default()).unwrap();
        let handle = CoreHandle {
            tx,
            events: broadcast::channel(1).0,
            closing: watch::Sender::new(false),
            sites: Sites::fixed(ExtractCx::new(net), Registry::new()),
            cookies: cookies::Cookies::load(&CoreConfig::new("")),
            timer: tokio::runtime::Handle::current(),
            runtime: None,
        };
        (handle, queue)
    }

    /// Long enough for the slowest machine: only a call that never ends
    /// takes it.
    async fn ends<T>(call: impl Future<Output = T>) -> T {
        let limit = Duration::from_secs(60);
        tokio::time::timeout(limit, call).await.expect("it ends")
    }

    /// The command gets into the queue, and nobody takes it out any more.
    #[tokio::test]
    async fn a_call_whose_command_stays_in_the_queue_of_a_core_that_ended_ends() {
        let (core, mut queue) = handle();
        let (mut list, mut stop) = (pin!(core.list()), pin!(core.shutdown()));
        tokio::select! {
            biased;
            _ = &mut list => panic!("there is no core"),
            _ = &mut stop => panic!("there is no core"),
            () = std::future::ready(()) => {}
        }
        assert_eq!(queue.len(), 2);
        queue.close();
        assert!(matches!(ends(list).await, Err(CoreError::Shutdown)));
        assert!(matches!(ends(stop).await, Err(CoreError::Shutdown)));
        assert_eq!(queue.len(), 2);
    }

    #[tokio::test]
    async fn an_answer_that_came_right_before_the_end_counts() {
        let (core, mut queue) = handle();
        let mut call = pin!(core.shutdown());
        tokio::select! {
            biased;
            _ = &mut call => panic!("there is no core"),
            () = std::future::ready(()) => {}
        }
        let Some(Command::Shutdown(reply)) = queue.recv().await else {
            panic!("another command");
        };
        reply.send(Ok(())).unwrap();
        drop(queue);
        assert!(ends(call).await.is_ok());
    }
}
