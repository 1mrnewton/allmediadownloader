//! Why a download failed, as a kind a UI can act on plus words for the user.

use std::{
    error::Error,
    fmt, io,
    path::Path,
    str::FromStr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use allmedia_assemble::{AssembleError, PartError};
use allmedia_engine::EngineError;
use allmedia_extract::ExtractError;
use allmedia_media::MediaError;
use allmedia_net::{NetError, RetryPolicy, StatusCode, Url};
use allmedia_stream::{PieceError, StreamError};
use serde::{Deserialize, Deserializer, Serialize};
use tracing::{error, warn};

use crate::naming::as_user_sees;

/// What the user reads when a download crashed. The details are in the log.
pub(crate) const CRASHED: &str = "the app hit an internal error with this download; try again";

/// What went wrong, in the terms a UI needs to choose what to offer: sign
/// in, try again later, pick another format, or nothing at all.
///
/// The words for the user are in [`Failure::message`] and in
/// [`crate::JobState::Failed`]; the kind of a job's last failure is in
/// [`crate::JobDetails::failure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FailureKind {
    /// The media is there but only for a signed-in user.
    SignInNeeded,
    /// Private, deleted, or the link is wrong.
    NotFound,
    /// Not available in the user's country.
    GeoBlocked,
    /// DRM-protected. Never downloaded.
    Drm,
    /// The media is only offered as a kind of stream the app cannot
    /// download yet: a form of HLS or DASH that is not handled.
    NeedsStreams,
    /// The media could be downloaded if ffmpeg were installed: nothing else
    /// here can make one file of its parts. The app never installs it.
    NeedsFfmpeg,
    /// A link or a kind of post the app does not handle.
    Unsupported,
    /// The page has no video or audio.
    NoMedia,
    /// The site is limiting how often it may be asked; later works.
    /// [`FailureFacts::retry_at`] says when, if the site does.
    RateLimited,
    /// The site said no for a reason of its own (a quota, an age check).
    Refused,
    /// The server, or the proxy on the way to it, could not be reached: no
    /// connection, a timeout, TLS.
    Network,
    /// The server answered with an HTTP error, or broke the protocol.
    Server,
    /// The file could not be written: no space, no permission, no folder. For
    /// no space, [`DiskProblem::Full`] has the numbers.
    Disk,
    /// The server now has another file behind the link than the one the
    /// download started with. What there was of the old one is gone; trying
    /// again downloads the new one from its start.
    FileChanged,
    /// The download link stopped working and no fresh one could be had, or it
    /// was one that works only once.
    LinkExpired,
    /// The format this download started with is no longer offered.
    FormatGone,
    /// The app got something wrong: a crash, or a site whose answer an
    /// extractor no longer understands. The log has the details.
    Internal,
    /// Anything else. Also what a kind written by a newer version of the
    /// app reads as.
    #[serde(other)]
    Other,
}

/// A failure: its kind, the words for the user, and what a program can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    /// A sentence for the user, without a full stop. A link in it has lost
    /// its query and login, which can hold secrets: the words are saved,
    /// shown and logged.
    pub message: String,
    pub facts: FailureFacts,
}

impl Failure {
    pub(crate) fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: shorten_links(&message.into()),
            facts: FailureFacts::default(),
        }
    }

    /// Something the disk did not do.
    pub(crate) fn disk(problem: DiskProblem, message: impl Into<String>) -> Self {
        let facts = FailureFacts {
            disk: Some(problem),
            ..FailureFacts::default()
        };
        Self::new(FailureKind::Disk, message).with(facts)
    }

    /// The same for a file or a folder of a download that is made of parts.
    /// A piece of a stream means nothing to the user, so its place is only in
    /// the log.
    fn disk_at(path: &Path, source: &io::Error) -> Self {
        warn!("{}: {source}", path.display());
        let place = as_user_sees(path).display();
        let problem = DiskProblem::from(source);
        let words = match problem {
            DiskProblem::Full { .. } => format!(
                "not enough space on the disk that {place} is on; free up some and try again"
            ),
            _ => format!("{place}: {source}"),
        };
        Self::disk(problem, words)
    }

    pub(crate) fn with(self, facts: FailureFacts) -> Self {
        Self { facts, ..self }
    }

    /// Whether a site has said this, so that there was somebody. Only what is
    /// sure: a connection that broke off can be the network's fault too.
    ///
    /// `was_answered`: a server has answered since this was tried. Without
    /// that these words are the extractor's own: some links alone tell that
    /// they need signing in.
    pub(crate) fn is_an_answer(&self, was_answered: bool) -> bool {
        use FailureKind as K;
        let site_says = [
            K::SignInNeeded,
            K::NotFound,
            K::GeoBlocked,
            K::RateLimited,
            K::Refused,
            K::NoMedia,
        ];
        self.facts.status.is_some() || was_answered && site_says.contains(&self.kind)
    }

    /// Something that went wrong on the way to a server.
    pub(crate) fn of_net(e: &NetError) -> Self {
        Self::new(net_kind(e), e.to_string()).with(net_facts(e))
    }
}

/// What is known about a failure beside its kind, for a UI that has its own
/// words. Nobody needs to look for these in [`Failure::message`].
///
/// Everything here may be unknown, and is for a job that failed under an
/// older version. New facts are added as fields; outside this crate the
/// struct is built only through [`Default`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct FailureFacts {
    /// The HTTP status of the answer that ended the download, such as 404.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The server wants to be left alone until then, in Unix seconds: it said
    /// how long, and the clock was asked when that arrived. Only with
    /// [`FailureKind::RateLimited`]. What there is of the download is kept, and
    /// before this a new try ends the same way. It can be as far off as a
    /// server likes, up to a year.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<i64>,
    /// What was wrong with the disk. Always there with
    /// [`FailureKind::Disk`].
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_or_other"
    )]
    pub disk: Option<DiskProblem>,
    /// The page was read, and an extractor did not understand it: the site
    /// has changed, most likely, and an update of the app may help.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub page_not_understood: bool,
    /// The link is a list of more items than one link may become downloads.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub list_too_long: bool,
    /// What the link is, if it is of a kind that is known and not handled: its
    /// name in the plural, such as "GitHub repositories".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_handled: Option<Box<str>>,
    /// What the user can do about that, as the end of a sentence: "open a
    /// release and copy the link of a file".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instead: Option<Box<str>>,
    /// What was wrong with a torrent. Its [`FailureKind`] is only the
    /// nearest of those that count for every download.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub torrent: Option<TorrentProblem>,
    /// The server that no connection could be made to, if that is what went
    /// wrong ([`FailureKind::Network`] can also be one that broke off). Boxed
    /// to keep a [`Failure`] small, and with it every `Result` around it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreached: Option<Box<Unreached>>,
    /// The server that said that signing in is needed
    /// ([`FailureKind::SignInNeeded`], or the status 401 or 403) had been sent
    /// cookies that the user had handed over. That login no longer works, or
    /// its user can't see this either.
    ///
    /// `false` if only other servers got some, such as that of the page whose
    /// file was refused, or one that has sent the request on to this one. Also
    /// if that was a site's own way to a sign-in page on another server.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cookies_sent: bool,
}

/// A server that could not be reached: its name was not found, or no
/// connection to it was made.
///
/// Built outside this crate only through [`Default`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct Unreached {
    /// Its scheme, host and port, such as `https://files.example`. Never more
    /// of a link.
    pub server: String,
    /// The connection was refused. Most often the machine is there then, and
    /// the server is not running.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub refused: bool,
    /// It is the proxy on the way to the site.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_proxy: bool,
}

impl Unreached {
    fn of(e: &NetError) -> Option<Self> {
        Some(Self {
            server: e.unreached()?.origin().ascii_serialization(),
            refused: e.is_refused_connection(),
            is_proxy: e.proxy_failure().is_some(),
        })
    }
}

impl FailureFacts {
    /// What the versions before these facts said only in the words of a
    /// failure, `reason`. For their records alone, where there is nothing
    /// else to read. Only what those words are sure about: a file that was
    /// "not found" can have been a folder, or a disk that was not connected.
    pub(crate) fn from_old_words(kind: FailureKind, reason: &str) -> Self {
        let mut facts = Self::default();
        let has = |words: &str| reason.contains(words);
        match kind {
            FailureKind::Server | FailureKind::RateLimited => {
                facts.status = number_after(reason, "server returned ");
            }
            FailureKind::Disk => {
                let code = number_after(reason, "(os error ").map(io::Error::from_raw_os_error);
                facts.disk = code
                    .map(|e| DiskProblem::from(&e))
                    .filter(|problem| matches!(problem, DiskProblem::Full { .. }));
            }
            FailureKind::Internal => {
                facts.page_not_understood =
                    has("unexpected response from the site") || has("too many redirects between");
            }
            FailureKind::Unsupported => {
                facts.list_too_long =
                    has("one link can't become more than") || has("choose no more than");
                if let Some((before, after)) = reason.split_once(" aren't supported yet") {
                    // A link that led elsewhere is named in front.
                    let name = before.rsplit(": ").next().unwrap_or(before);
                    facts.not_handled = Some(name.into());
                    facts.instead = after.strip_prefix("; ").map(Into::into);
                }
            }
            _ => {}
        }
        facts
    }
}

/// The number that `text` has right after `words`.
fn number_after<T: FromStr>(text: &str, words: &str) -> Option<T> {
    let (_, rest) = text.split_once(words)?;
    let end = rest.find(|c: char| !c.is_ascii_digit());
    rest[..end.unwrap_or(rest.len())].parse().ok()
}

/// What can be wrong with the disk a file is to be saved on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiskProblem {
    /// The file doesn't fit, or a quota is used up. What was downloaded is
    /// kept.
    Full {
        /// How much is needed and how much there is, if anybody knows.
        #[serde(default)]
        room: Option<DiskFull>,
    },
    /// The app may not write there, or nobody may.
    NoPermission,
    /// The folder is not there: deleted, or on a disk that isn't connected.
    MissingFolder,
    /// The download has begun in this folder, and what it left there is out of
    /// reach ([`crate::JobDetails::out_of_reach`]): the folder is gone, or
    /// there is another one in its place, as where a disk is not connected.
    ///
    /// Nothing was downloaded and nothing touched. The job goes on when the
    /// folder is back. It doesn't start over by itself, which would leave the
    /// old file on its disk for good: whoever wants that removes the job and
    /// adds its link again. [`crate::CoreHandle::waits_for_folder`] tells
    /// without a try.
    Away,
    /// Any other, also one from a newer version of the app.
    #[serde(other)]
    Other,
}

/// What can be wrong with a torrent. That nobody is there to download from is
/// no failure: [`crate::TorrentTrouble`] says so while it goes on looking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TorrentProblem {
    /// A magnet link, and nobody could be reached who says what is in its
    /// torrent. Trying again asks once more. With [`FailureKind::Network`].
    NoDetails,
    /// A torrent file that is damaged, or none at all. With
    /// [`FailureKind::Unsupported`].
    Unreadable,
    /// This torrent is in the list already, as the job
    /// [`crate::JobDetails::same_as`]. Only of a link to a torrent file: one
    /// that is added as what it is is refused at once
    /// ([`crate::CoreError::SameTorrent`]).
    AlreadyInList,
    /// Files that were complete are not any more as the torrent has them.
    /// Trying again downloads the parts that are damaged, but only of files
    /// that are the torrent's: nothing is written to one that was there
    /// before it.
    DataDamaged,
    /// Something else, or a problem that only a newer version knows.
    #[serde(other)]
    Other,
}

/// `serde(other)` takes only names it does not know. A problem of a newer
/// version can have data with its name, and one that is known can have other
/// data: neither may cost the facts beside it.
fn known_or_other<'de, D>(from: D) -> Result<Option<DiskProblem>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(saved) = Option::<serde_json::Value>::deserialize(from)? else {
        return Ok(None);
    };
    let is_full = saved.get("full").is_some();
    let known = serde_json::from_value(saved);
    Ok(Some(known.unwrap_or(match is_full {
        true => DiskProblem::Full { room: None },
        false => DiskProblem::Other,
    })))
}

impl DiskProblem {
    /// The same problem after a look at `folder`, where the file goes. The
    /// errors do not tell this much: "not found" can be the folder or a file
    /// in it. And where a disk is not connected, making the folder anew is
    /// refused, because the place for disks belongs to the system.
    pub(crate) fn of_folder(self, folder: &Path) -> Self {
        if matches!(self, Self::Full { .. } | Self::Away) {
            return self;
        }
        match std::fs::metadata(folder) {
            Ok(found) if !found.is_dir() => Self::MissingFolder,
            Ok(_) if self == Self::MissingFolder => Self::Other,
            Ok(_) => self,
            Err(e) => match Self::from(&e) {
                Self::MissingFolder => Self::MissingFolder,
                // It may be there, and nobody can look.
                _ => self,
            },
        }
    }
}

impl From<&io::Error> for DiskProblem {
    fn from(e: &io::Error) -> Self {
        use io::ErrorKind as K;
        match e.kind() {
            K::StorageFull | K::QuotaExceeded => Self::Full { room: None },
            K::PermissionDenied | K::ReadOnlyFilesystem => Self::NoPermission,
            K::NotFound | K::NotADirectory => Self::MissingFolder,
            _ => Self::Other,
        }
    }
}

/// How much room there was when a file did not fit on its disk
/// ([`DiskProblem::Full`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskFull {
    /// Bytes the rest of the download needs, with a few megabytes to spare.
    pub needed: u64,
    /// Bytes that were free.
    pub free: u64,
}

impl DiskFull {
    /// Bytes to free before another try can work. 0 if there seems to be
    /// room again: something else had filled the disk for a moment.
    pub fn missing(&self) -> u64 {
        self.needed.saturating_sub(self.free)
    }
}

/// The words for the user, as in [`Failure::message`].
impl fmt::Display for DiskFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.missing() {
            0 => write!(
                f,
                "the disk was full for a moment; {} are free now, so try again",
                size(self.free, false)
            ),
            missing => write!(
                f,
                "not enough space on the disk: {} needed, {} free; free up {} and try again",
                size(self.needed, true),
                size(self.free, false),
                size(missing, true)
            ),
        }
    }
}

/// A number of bytes for people, in units of 1024 like the rest of the app.
/// What is to be there is rounded up, and what there is, down: whoever frees
/// as much as it says has done enough.
pub(crate) fn size(bytes: u64, up: bool) -> String {
    // In tenths of a unit.
    let tenths = |unit: u128| {
        let tenths = u128::from(bytes) * 10;
        if up {
            tenths.div_ceil(unit)
        } else {
            tenths / unit
        }
    };
    let (mut unit, mut name) = (1, "B");
    for larger in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        // What would read "1024.0" belongs to the next one.
        if tenths(unit) < 10_240 {
            break;
        }
        unit *= 1024;
        name = larger;
    }
    match tenths(unit) {
        _ if unit == 1 => format!("{bytes} B"),
        tenths => format!("{}.{} {name}", tenths / 10, tenths % 10),
    }
}

/// What a run that failed tells the actor.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RunFailure {
    /// For the user. Boxed to keep every `Result` of a run small.
    pub(crate) failure: Box<Failure>,
    pub(crate) data: Data,
}

/// What a failure means for the bytes that were downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Data {
    /// They are there, and the next run goes on from them.
    Kept,
    /// They are there and no use to anybody.
    Useless,
    /// The partial file went away while it was written. If there is one now,
    /// it is another download's.
    Gone,
}

impl RunFailure {
    /// What is protected is never downloaded, whoever finds it out and when:
    /// what there is of it has no use.
    fn new(failure: Failure, data: Data) -> Self {
        let data = match data {
            Data::Kept if failure.kind == FailureKind::Drm => Data::Useless,
            data => data,
        };
        Self {
            failure: Box::new(failure),
            data,
        }
    }

    /// The same with a better reason. That the page has expired as well is
    /// none: what is known about the answer to the link is worth more.
    pub(crate) fn because(self, why: Failure) -> Self {
        let is_expired = |failure: &Failure| failure.kind == FailureKind::LinkExpired;
        if is_expired(&self.failure) && is_expired(&why) && why.facts == FailureFacts::default() {
            return self;
        }
        Self::new(why, self.data)
    }
}

impl From<Failure> for RunFailure {
    fn from(failure: Failure) -> Self {
        Self::new(failure, Data::Kept)
    }
}

impl From<EngineError> for RunFailure {
    fn from(e: EngineError) -> Self {
        let data = Data::after(&e);
        Self::new(e.into(), data)
    }
}

impl From<AssembleError> for RunFailure {
    fn from(e: AssembleError) -> Self {
        let of_a_file = match &e {
            AssembleError::Part { cause, .. } => match &**cause {
                PartError::File(e) => Some(e),
                _ => None,
            },
            _ => None,
        };
        let data = match &e {
            AssembleError::Part { .. } => of_a_file.map_or(Data::Kept, Data::after),
            // Every new try would end the same way.
            AssembleError::Finish { cause, .. }
                if matches!(**cause, MediaError::InputUnreadable { .. }) =>
            {
                Data::Useless
            }
            AssembleError::OutOfStep { .. } => Data::Useless,
            _ => Data::Kept,
        };
        Self::new(e.into(), data)
    }
}

impl Data {
    fn after(e: &EngineError) -> Self {
        match e {
            // They are the beginning of a file that no longer exists.
            EngineError::FileChanged(_) => Self::Useless,
            e if e.is_partial_file_gone() => Self::Gone,
            _ => Self::Kept,
        }
    }
}

/// `text` with every link in it cut down to its scheme, host and path.
///
/// Done for all words at one place: links get into them from the errors of
/// extractors, of the engine, and from what a site itself says.
pub(crate) fn shorten_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(colon) = rest.find("://") {
        let before = &rest[..colon];
        let scheme = before
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c)))
            // The character found can be longer than a byte.
            .map_or(0, |i| {
                i + before[i..].chars().next().map_or(1, char::len_utf8)
            });
        out.push_str(&rest[..scheme]);
        let link = &rest[scheme..];
        // A `Url` writes none of these as they are. It does write a backtick
        // into a query, so that one ends no link.
        let end = link
            .find(|c: char| c.is_whitespace() || "\"<>".contains(c))
            .unwrap_or(link.len());
        // The punctuation of the sentence is not the link's.
        let end = link[..end]
            .trim_end_matches([')', '\'', '`', ',', '.', ';', ':'])
            .len()
            .max(colon - scheme + "://".len());
        out.push_str(&shorten_link(&link[..end]));
        rest = &link[end..];
    }
    out.push_str(rest);
    out
}

fn shorten_link(link: &str) -> String {
    let Ok(mut url) = Url::parse(link) else {
        // Not a link after all, or one too odd to tell its parts apart.
        let scheme = link.split("://").next().unwrap_or_default();
        return format!("{scheme}://...");
    };
    url.set_query(None);
    url.set_fragment(None);
    // These fail only for links that cannot carry a login.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.into()
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for Failure {}

/// The kind of a failure to talk to a server.
fn net_kind(e: &NetError) -> FailureKind {
    // A status first: a transport error can carry one too.
    if let Some(status) = e.status() {
        return if status == StatusCode::TOO_MANY_REQUESTS || long_wait(e).is_some() {
            FailureKind::RateLimited
        } else {
            FailureKind::Server
        };
    }
    match e {
        NetError::Transport(_) | NetError::Proxy { .. } => FailureKind::Network,
        // The server answered; `status()` covered the first above.
        NetError::Status { .. } | NetError::BadRedirect { .. } => FailureKind::Server,
        // A proxy setting or a link without a host got past the checks that
        // should have stopped them: that is ours to fix.
        NetError::Config(_) | NetError::NoHost(_) => FailureKind::Internal,
        _ => FailureKind::Other,
    }
}

/// The moment after `wait`, in Unix seconds. Rounded up, so that it is never
/// too early.
fn in_unix_seconds(wait: Duration) -> i64 {
    const YEAR: Duration = Duration::from_secs(365 * 24 * 60 * 60);
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let then = now.unwrap_or_default() + wait.min(YEAR);
    i64::try_from(then.as_secs() + u64::from(then.subsec_nanos() > 0)).unwrap_or(i64::MAX)
}

/// The facts about a server that turns requests away for now, with `answer`.
fn limit_facts(wait: Option<Duration>, answer: &NetError) -> FailureFacts {
    FailureFacts {
        retry_at: wait.map(in_unix_seconds),
        ..net_facts(answer)
    }
}

/// How long the server wants to be left alone, if that is more than a client
/// waits before it asks again.
fn long_wait(e: &NetError) -> Option<Duration> {
    let is_for_now = RetryPolicy::is_retryable_status(e.status()?);
    let wait = e.retry_after().filter(|_| is_for_now)?;
    (wait > RetryPolicy::default().max_delay).then_some(wait)
}

fn net_facts(e: &NetError) -> FailureFacts {
    FailureFacts {
        status: e.status().map(|status| status.as_u16()),
        retry_at: long_wait(e).map(in_unix_seconds),
        unreached: Unreached::of(e).map(Box::new),
        ..FailureFacts::default()
    }
}

impl From<NetError> for Failure {
    fn from(e: NetError) -> Self {
        Self::of_net(&e)
    }
}

impl From<ExtractError> for Failure {
    fn from(e: ExtractError) -> Self {
        let mut facts = FailureFacts::default();
        let kind = match e.reason() {
            ExtractError::Unsupported(_) => FailureKind::Unsupported,
            ExtractError::NotSupported(what) => {
                let (name, instead) = match what.split_once("; ") {
                    Some((name, instead)) => (name, Some(instead)),
                    None => (*what, None),
                };
                facts.not_handled = Some(name.into());
                facts.instead = instead.map(Into::into);
                FailureKind::Unsupported
            }
            ExtractError::NoMedia(_) => FailureKind::NoMedia,
            // The job path downloads a plain file as it is and never gets
            // here with one. Where it does end here, video or audio was
            // wanted and the link has none.
            ExtractError::PlainFile(_) => FailureKind::NoMedia,
            ExtractError::LoginRequired => FailureKind::SignInNeeded,
            ExtractError::NotFound => FailureKind::NotFound,
            ExtractError::GeoBlocked => FailureKind::GeoBlocked,
            ExtractError::Drm => FailureKind::Drm,
            ExtractError::RateLimited => FailureKind::RateLimited,
            ExtractError::Refused(_) => FailureKind::Refused,
            // The site changed under an extractor, or extractors handed a
            // link round in a circle: both are fixed in the app, not by the
            // user.
            ExtractError::Parse { .. } | ExtractError::RedirectLoop(_) => {
                facts.page_not_understood = true;
                FailureKind::Internal
            }
            ExtractError::Net(e) => {
                let kind = net_kind(e);
                if kind == FailureKind::RateLimited {
                    return Self::new(kind, e.limit_words()).with(net_facts(e));
                }
                facts = net_facts(e);
                kind
            }
            _ => FailureKind::Other,
        };
        Self::new(kind, e.to_string()).with(facts)
    }
}

impl From<EngineError> for Failure {
    fn from(e: EngineError) -> Self {
        let kind = match &e {
            EngineError::Net(net) => {
                return Self::new(net_kind(net), e.to_string()).with(net_facts(net));
            }
            EngineError::RateLimited { wait, answer } => {
                let facts = limit_facts(*wait, answer);
                return Self::new(FailureKind::RateLimited, e.to_string()).with(facts);
            }
            EngineError::DiskFull { needed, free } => {
                let (needed, free) = (*needed, *free);
                let room = DiskFull { needed, free };
                return Self::disk(DiskProblem::Full { room: Some(room) }, room.to_string());
            }
            // The engine reports a crash of its own task as an I/O error
            // that wraps the task's end. Its words are for the log.
            EngineError::Io(e)
                if e.get_ref()
                    .is_some_and(|inner| inner.is::<tokio::task::JoinError>()) =>
            {
                error!("the download engine crashed: {e}");
                return Self::new(FailureKind::Internal, CRASHED);
            }
            EngineError::Io(cause) => return Self::disk(cause.into(), e.to_string()),
            EngineError::Protocol(_) => FailureKind::Server,
            EngineError::NoContent(status) => {
                let facts = FailureFacts {
                    status: Some(status.as_u16()),
                    ..FailureFacts::default()
                };
                return Self::new(FailureKind::Server, e.to_string()).with(facts);
            }
            EngineError::LinkExpired => FailureKind::LinkExpired,
            EngineError::FileChanged(_) => FailureKind::FileChanged,
            _ => FailureKind::Other,
        };
        Self::new(kind, e.to_string())
    }
}

/// The failure of the first request for a file whose link has just been
/// looked at, and answered. A link that is refused right after that was good
/// for one request, as some download pages make them, and the look used it.
pub(crate) fn after_a_look(e: EngineError) -> Failure {
    let status = match &e {
        EngineError::Net(e) => e.status(),
        _ => None,
    };
    if matches!(status, Some(StatusCode::FORBIDDEN | StatusCode::GONE)) {
        let words = "this link seems to work only once, and checking it used it up; \
                     get a fresh link where this one came from";
        return Failure::new(FailureKind::LinkExpired, words).with(FailureFacts {
            status: status.map(|status| status.as_u16()),
            ..FailureFacts::default()
        });
    }
    e.into()
}

impl From<StreamError> for Failure {
    fn from(e: StreamError) -> Self {
        let mut facts = FailureFacts::default();
        let kind = match &e {
            // In the words the other ways to find these out have.
            StreamError::Drm { .. } => return ExtractError::Drm.into(),
            StreamError::Expired { status, .. } => {
                facts.status = (*status != 0).then_some(*status);
                return Self::from(EngineError::LinkExpired).with(facts);
            }
            // The words and the numbers a single file has for it.
            StreamError::NoRoom { needed, free } => {
                let (needed, free) = (*needed, *free);
                return EngineError::DiskFull { needed, free }.into();
            }
            StreamError::Live => {
                return Self::new(
                    FailureKind::Unsupported,
                    "this is a live stream, which can't be downloaded while it runs",
                );
            }
            StreamError::Net(e) => {
                facts = net_facts(e);
                net_kind(e)
            }
            StreamError::RateLimited { wait, answer } => {
                facts = limit_facts(*wait, answer);
                FailureKind::RateLimited
            }
            StreamError::Piece { cause, .. } | StreamError::Index { cause, .. } => {
                facts = piece_facts(cause);
                piece_kind(cause)
            }
            StreamError::Io { path, source } => return Self::disk_at(path, source),
            StreamError::Busy { .. } => return Self::disk(DiskProblem::Other, e.to_string()),
            StreamError::NoSegments => FailureKind::NoMedia,
            // Well formed, and more than the app can do yet.
            StreamError::Encrypted
            | StreamError::Unsupported(_)
            | StreamError::Track { .. }
            | StreamError::NotMediaPlaylist => FailureKind::NeedsStreams,
            StreamError::Playlist(_)
            | StreamError::Manifest(_)
            | StreamError::PlaylistTooLarge { .. }
            | StreamError::LinkTooLong { .. }
            | StreamError::PlaylistLinkTooLong { .. }
            | StreamError::LinksTooLarge { .. }
            | StreamError::TooManySegments { .. }
            | StreamError::TooLarge { .. }
            | StreamError::BadLink { .. }
            | StreamError::PieceLink { .. } => FailureKind::Server,
            // A header an extractor made up, or a fetch nobody cancelled.
            StreamError::BadHeader(_) | StreamError::Cancelled => FailureKind::Internal,
            _ => FailureKind::Other,
        };
        Self::new(kind, e.to_string()).with(facts)
    }
}

/// The kind of a failure to get one piece of a stream.
fn piece_kind(e: &PieceError) -> FailureKind {
    match e {
        PieceError::Status(429) => FailureKind::RateLimited,
        PieceError::Transport(e) => net_kind(e),
        PieceError::Status(_)
        | PieceError::Empty
        | PieceError::Short { .. }
        | PieceError::TooLarge { .. }
        | PieceError::Range(_)
        | PieceError::WebPage => FailureKind::Server,
        _ => FailureKind::Other,
    }
}

fn piece_facts(e: &PieceError) -> FailureFacts {
    match e {
        PieceError::Transport(e) => net_facts(e),
        PieceError::Status(status) => FailureFacts {
            status: Some(*status),
            ..FailureFacts::default()
        },
        _ => FailureFacts::default(),
    }
}

impl From<PartError> for Failure {
    fn from(e: PartError) -> Self {
        match e {
            PartError::File(e) => e.into(),
            PartError::Stream(e) => e.into(),
            e => crashed(&e),
        }
    }
}

impl From<AssembleError> for Failure {
    fn from(e: AssembleError) -> Self {
        let kind = match e {
            // What went wrong counts, not in which of the parts.
            AssembleError::Part { cause, .. } => return (*cause).into(),
            AssembleError::Finish { ref cause, .. } => {
                // With the file it is about, which the message leaves out.
                warn!("putting a download together failed: {cause}");
                match &**cause {
                    MediaError::Io { source, .. } => {
                        return Self::disk(source.into(), e.to_string());
                    }
                    MediaError::InputMissing { .. } => {
                        return Self::disk(DiskProblem::Other, e.to_string());
                    }
                    MediaError::Unsupported(_) | MediaError::InputUnfit { .. } => {
                        FailureKind::Unsupported
                    }
                    MediaError::Protected { .. } => return ExtractError::Drm.into(),
                    // The words are the backend's own, for a bug report.
                    MediaError::Backend { .. } => {
                        return Self::new(
                            FailureKind::Internal,
                            "the video and its sound were downloaded but could not be put \
                             together; the log has the details",
                        );
                    }
                    // The site sent something that is damaged, mostly.
                    _ => FailureKind::Server,
                }
            }
            AssembleError::DestinationExists { .. }
            | AssembleError::Busy { .. }
            | AssembleError::NotAWorkFolder { .. } => {
                return Self::disk(DiskProblem::Other, e.to_string());
            }
            AssembleError::Io {
                ref path,
                ref source,
            } => return Self::disk_at(path, source),
            AssembleError::Unsupported(_) | AssembleError::Changes { .. } => {
                FailureKind::Unsupported
            }
            AssembleError::OutOfStep { .. } => FailureKind::NeedsStreams,
            AssembleError::Invalid(_) => FailureKind::Internal,
            _ => return crashed(&e),
        };
        Self::new(kind, e.to_string())
    }
}

/// The words of a crash are for the log.
fn crashed(e: &dyn Error) -> Failure {
    error!("putting a download together crashed: {e}");
    Failure::new(FailureKind::Internal, CRASHED)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Arc;

    use allmedia_extract::Elsewhere;
    use allmedia_net::{Net, NetConfig};
    use allmedia_store::JobId;
    use allmedia_stream::{
        BoxFuture, Decryptor, EncryptedPiece, FetchOptions, StreamRequest, aes::Aes128Error, fetch,
    };
    use allmedia_testkit::{Page, serve_pages};

    use super::*;
    use crate::naming::work_path;

    fn url() -> Url {
        Url::parse("https://site.example/watch/1").unwrap()
    }

    #[test]
    fn no_room_says_how_much_to_free() {
        let full = |needed, free| {
            let e = EngineError::DiskFull { needed, free };
            let file = RunFailure::from(e);
            assert_eq!(file.failure.kind, FailureKind::Disk);
            assert_eq!(file.data, Data::Kept);
            let room = DiskFull { needed, free };
            let full = DiskProblem::Full { room: Some(room) };
            assert_eq!(file.failure.facts.disk, Some(full));
            (room.missing(), file.failure.message)
        };
        const MB: u64 = 1 << 20;
        assert_eq!(
            full(5000 * MB, 3800 * MB),
            (
                1200 * MB,
                "not enough space on the disk: 4.9 GB needed, 3.7 GB free; \
                 free up 1.2 GB and try again"
                    .into()
            )
        );
        let (missing, words) = full(5 * MB, 9 * MB);
        assert_eq!(missing, 0);
        assert!(words.contains("9.0 MB are free now"), "{words}");

        let other = RunFailure::from(EngineError::LinkExpired);
        assert_eq!(other.failure.facts, FailureFacts::default());
    }

    #[test]
    fn nothing_is_kept_of_what_is_protected() {
        let drm = || Failure::from(ExtractError::Drm);
        assert_eq!(RunFailure::from(drm()).data, Data::Useless);
        let gone = Failure::from(ExtractError::NotFound);
        assert_eq!(RunFailure::from(gone).data, Data::Kept);
        // The page said it when it was asked for a fresh link.
        let expired = || RunFailure::from(EngineError::LinkExpired);
        assert_eq!(expired().data, Data::Kept);
        assert_eq!(expired().because(drm()).data, Data::Useless);
        // The media itself said it.
        let protected = AssembleError::Finish {
            part: None,
            cause: Box::new(MediaError::Protected {
                path: "part-0".into(),
                mark: "encv".into(),
            }),
        };
        let failed = RunFailure::from(protected);
        assert_eq!(
            (failed.failure.kind, failed.data),
            (FailureKind::Drm, Data::Useless)
        );
    }

    #[test]
    fn a_stream_that_was_refused_keeps_the_answer() {
        let refused = |status| {
            RunFailure::from(Failure::from(StreamError::Expired {
                piece: None,
                status,
                answer: None,
            }))
        };
        let other = Failure::from(EngineError::LinkExpired);
        let failed = refused(403).failure;
        assert_eq!(
            (failed.kind, &failed.message),
            (other.kind, &other.message),
            "the words of any link that has expired"
        );
        assert_eq!(failed.facts.status, Some(403));
        // The page has gone the same way, which says nothing new.
        assert_eq!(refused(403).because(other.clone()).failure, failed);
        // Why there was no fresh link says more.
        let gone = Failure::from(ExtractError::NotFound);
        assert_eq!(*refused(403).because(gone.clone()).failure, gone);
        // Nobody has answered.
        assert_eq!(*refused(0).failure, other);
    }

    #[test]
    fn sizes_are_rounded_to_the_safe_side() {
        for (bytes, up, down) in [
            (0, "0 B", "0 B"),
            (1023, "1023 B", "1023 B"),
            (1024, "1.0 KB", "1.0 KB"),
            (1025, "1.1 KB", "1.0 KB"),
            ((1 << 20) - 1, "1.0 MB", "1023.9 KB"),
            (1 << 30, "1.0 GB", "1.0 GB"),
            (u64::MAX, "16.0 EB", "15.9 EB"),
        ] {
            assert_eq!((&*size(bytes, true), &*size(bytes, false)), (up, down));
        }
    }

    #[test]
    fn a_link_that_is_refused_after_a_look_works_once() {
        for (code, kind) in [
            (403, FailureKind::LinkExpired),
            (410, FailureKind::LinkExpired),
            (401, FailureKind::Server),
            (404, FailureKind::Server),
            (429, FailureKind::RateLimited),
        ] {
            let failure = after_a_look(status(code).into());
            assert_eq!(failure.kind, kind, "{code}");
            let is_once = kind == FailureKind::LinkExpired;
            assert_eq!(failure.message.contains("only once"), is_once);
        }
    }

    fn status(code: u16) -> NetError {
        NetError::Status {
            status: StatusCode::from_u16(code).unwrap(),
            url: Box::new(url()),
            retry_after: None,
        }
    }

    #[test]
    fn every_extractor_error_has_its_kind() {
        use FailureKind as K;
        let cases = [
            (ExtractError::Unsupported(url()), K::Unsupported),
            (ExtractError::NotSupported("photo posts"), K::Unsupported),
            (ExtractError::NoMedia(url()), K::NoMedia),
            (ExtractError::PlainFile(url()), K::NoMedia),
            (ExtractError::parse("site", "no player data"), K::Internal),
            (ExtractError::RedirectLoop(url()), K::Internal),
            (ExtractError::LoginRequired, K::SignInNeeded),
            (ExtractError::NotFound, K::NotFound),
            (ExtractError::GeoBlocked, K::GeoBlocked),
            (ExtractError::Drm, K::Drm),
            (ExtractError::RateLimited, K::RateLimited),
            (
                ExtractError::Refused("the daily quota is used up".into()),
                K::Refused,
            ),
            (ExtractError::Net(status(500)), K::Server),
            (ExtractError::Net(status(429)), K::RateLimited),
            (
                ExtractError::Elsewhere(Box::new(Elsewhere {
                    link: url(),
                    to: url(),
                    error: ExtractError::NoMedia(url()),
                })),
                K::NoMedia,
            ),
        ];
        for (error, kind) in cases {
            let text = match &error {
                // Here they are those of a download that ends so.
                ExtractError::Net(e) if kind == K::RateLimited => e.limit_words(),
                error => error.to_string(),
            };
            let failure = Failure::from(error);
            assert_eq!(failure.kind, kind, "{text}");
            assert_eq!(failure.message, text, "the words stay the error's own");
        }
    }

    #[test]
    fn links_in_the_words_lose_their_secrets() {
        let cases = [
            ("the disk is full", "the disk is full"),
            (
                "no video or audio found on https://me:pw@site.example/watch/1?sig=abc&e=1#t",
                "no video or audio found on https://site.example/watch/1",
            ),
            (
                "timed out (http://127.0.0.1:81/a?k=1), then https://b.example/c'd?k=2.",
                "timed out (http://127.0.0.1:81/a), then https://b.example/c'd.",
            ),
            (
                "said \"see https://b.example/x?k=(1)&e=2\" and left",
                "said \"see https://b.example/x\" and left",
            ),
            (
                "nothing on http://127.0.0.1:81/blog?k=a`t0psecret, sorry",
                "nothing on http://127.0.0.1:81/blog, sorry",
            ),
            (
                "open `https://b.example/x?k=1` first",
                "open `https://b.example/x` first",
            ),
            (
                "Zugriff auf\u{a0}…https://b.example/?k",
                "Zugriff auf\u{a0}…https://b.example/",
            ),
            ("odd: http://?k=1 and ://?k=2", "odd: http://... and ://..."),
            ("cut off at https://", "cut off at https://..."),
        ];
        for (text, want) in cases {
            assert_eq!(Failure::new(FailureKind::Other, text).message, want);
        }

        // Whatever a query holds, as a `Url` writes it.
        let odd: String = (' '..='~').filter(|c| *c != '#').collect();
        let url = Url::parse(&format!("https://b.example/x?{odd}secret")).unwrap();
        assert_eq!(
            Failure::new(FailureKind::Other, format!("no media on {url}")).message,
            "no media on https://b.example/x"
        );

        // Whichever way a link gets into an error.
        let link = || Url::parse("https://me:pw@site.example/watch/1?sig=abc").unwrap();
        for error in [
            ExtractError::Unsupported(link()),
            ExtractError::NoMedia(link()),
            ExtractError::PlainFile(link()),
            ExtractError::RedirectLoop(link()),
            ExtractError::parse("site", format!("no data on {}", link())),
            ExtractError::Refused(format!("open {} in the app", link())),
            ExtractError::Elsewhere(Box::new(Elsewhere {
                link: link(),
                to: link(),
                error: ExtractError::Net(NetError::Status {
                    status: StatusCode::NOT_FOUND,
                    url: Box::new(link()),
                    retry_after: None,
                }),
            })),
        ] {
            let message = Failure::from(error).message;
            assert!(
                message.contains("https://site.example/watch/1"),
                "{message}"
            );
            for secret in ["?", "@", "abc", "pw"] {
                assert!(!message.contains(secret), "{message}");
            }
        }
    }

    #[test]
    fn every_engine_error_has_its_kind() {
        use FailureKind as K;
        let disk = std::io::Error::new(std::io::ErrorKind::StorageFull, "no space left");
        let cases = [
            (EngineError::Net(status(404)), K::Server),
            (EngineError::Net(status(429)), K::RateLimited),
            (
                EngineError::Net(NetError::Config("bad proxy".into())),
                K::Internal,
            ),
            (EngineError::Net(NetError::NoHost(url())), K::Internal),
            (
                EngineError::Net(NetError::Proxy {
                    failure: allmedia_net::ProxyFailure::LoginRequired,
                    proxy: Box::new(url()),
                    source: None,
                }),
                K::Network,
            ),
            (
                EngineError::Net(NetError::BadRedirect { to: url() }),
                K::Server,
            ),
            (EngineError::Io(disk), K::Disk),
            (
                EngineError::Protocol("wrong Content-Range".into()),
                K::Server,
            ),
            (EngineError::NoContent(StatusCode::NO_CONTENT), K::Server),
            (EngineError::LinkExpired, K::LinkExpired),
            (
                EngineError::FileChanged("size was 1, is now 2".into()),
                K::FileChanged,
            ),
        ];
        for (error, kind) in cases {
            let text = error.to_string();
            assert_eq!(Failure::from(error).kind, kind, "{text}");
        }
    }

    #[test]
    fn what_the_errors_know_becomes_facts() {
        use io::ErrorKind as K;
        let facts = |failure: Failure| failure.facts;
        let with_status = |code| FailureFacts {
            status: Some(code),
            ..FailureFacts::default()
        };
        assert_eq!(
            facts(EngineError::Net(status(404)).into()),
            with_status(404)
        );
        assert_eq!(facts(status(429).into()), with_status(429));
        assert_eq!(facts(after_a_look(status(403).into())), with_status(403));
        assert_eq!(
            facts(ExtractError::Net(status(500)).into()),
            with_status(500)
        );
        let piece = StreamError::Piece {
            piece: allmedia_stream::PieceId::Segment(3),
            tries: 5,
            cause: PieceError::Status(410),
        };
        assert_eq!(facts(piece.into()), with_status(410));

        for error in [
            ExtractError::parse("site", "no player data"),
            ExtractError::RedirectLoop(url()),
            ExtractError::Elsewhere(Box::new(Elsewhere {
                link: url(),
                to: url(),
                error: ExtractError::parse("site", "no player data"),
            })),
        ] {
            assert!(facts(error.into()).page_not_understood);
        }
        assert_eq!(
            facts(ExtractError::NotFound.into()),
            FailureFacts::default()
        );

        for (kind, problem) in [
            (K::StorageFull, DiskProblem::Full { room: None }),
            (K::QuotaExceeded, DiskProblem::Full { room: None }),
            (K::PermissionDenied, DiskProblem::NoPermission),
            (K::ReadOnlyFilesystem, DiskProblem::NoPermission),
            (K::NotFound, DiskProblem::MissingFolder),
            (K::TimedOut, DiskProblem::Other),
        ] {
            let io = || io::Error::from(kind);
            let disk = |failure: Failure| {
                assert_eq!(failure.kind, FailureKind::Disk);
                failure.facts.disk.unwrap()
            };
            assert_eq!(disk(EngineError::Io(io()).into()), problem);
            let path = || std::path::PathBuf::from("a.mp4");
            let stream = StreamError::Io {
                path: path(),
                source: io(),
            };
            assert_eq!(disk(stream.into()), problem);
            let folder = AssembleError::Io {
                path: path(),
                source: io(),
            };
            assert_eq!(disk(folder.into()), problem);
            let finish = AssembleError::Finish {
                part: None,
                cause: Box::new(MediaError::io(path(), io())),
            };
            assert_eq!(disk(finish.into()), problem);
        }
    }

    #[test]
    fn a_full_disk_is_named_by_the_folder_and_not_by_a_piece() {
        let folder = Path::new("downloads");
        let work = work_path(&folder.join("Film.mp4"), JobId::new());
        let piece = work.join("part-0").join("seg-000003.ts.part");
        let said = |path: &Path, kind| {
            let io = || io::Error::from(kind);
            let stream = Failure::from(StreamError::Io {
                path: path.to_owned(),
                source: io(),
            });
            let part = Failure::from(AssembleError::Io {
                path: path.to_owned(),
                source: io(),
            });
            assert_eq!(stream, part);
            stream
        };
        for kind in [io::ErrorKind::StorageFull, io::ErrorKind::QuotaExceeded] {
            for path in [&piece, &work] {
                let failure = said(path, kind);
                assert_eq!(
                    failure.message,
                    "not enough space on the disk that downloads is on; free up some and try again"
                );
                let full = DiskProblem::Full { room: None };
                assert_eq!(failure.facts.disk, Some(full));
            }
        }
        let denied = said(&piece, io::ErrorKind::PermissionDenied).message;
        assert!(denied.starts_with("downloads: "), "{denied}");
        // A file of the user's own is named, and so is a folder of theirs.
        for own in ["Film.mp4", ".amd-old/Film.mp4"] {
            let own = folder.join(own);
            let failure = said(&own, io::ErrorKind::PermissionDenied);
            assert!(failure.message.starts_with(own.to_str().unwrap()));
        }
    }

    /// Has no room for the plain bytes of any piece.
    #[derive(Debug)]
    struct NoRoomToDecrypt;

    impl Decryptor for NoRoomToDecrypt {
        fn decrypt<'a>(
            &'a self,
            piece: EncryptedPiece<'a>,
        ) -> BoxFuture<'a, Result<(), Box<dyn Error + Send + Sync>>> {
            let full = Aes128Error::Io {
                piece: piece.piece,
                source: Arc::new(io::ErrorKind::StorageFull.into()),
            };
            Box::pin(async move { Err(full.into()) })
        }
    }

    #[tokio::test]
    async fn a_disk_that_fills_up_while_a_stream_is_decrypted_is_a_full_disk() {
        let list = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
                    #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
                    #EXTINF:4.0,\nseg.ts\n#EXT-X-ENDLIST\n";
        let base = serve_pages(vec![
            Page::new("/index.m3u8", "application/vnd.apple.mpegurl", list),
            Page::new("/seg.ts", "video/mp2t", [7; 32]),
        ])
        .await;
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-core-tests")
            .join(format!("full-while-decrypting-{}", std::process::id()));
        let work = work_path(&folder.join("Film.mp4"), JobId::new());
        std::fs::create_dir_all(&work).unwrap();

        let net = Net::new(&NetConfig::default()).unwrap();
        let link = Url::parse(&format!("{base}/index.m3u8")).unwrap();
        let options = FetchOptions {
            decryptor: Some(Arc::new(NoRoomToDecrypt)),
            ..FetchOptions::default()
        };
        let request = StreamRequest::new(link);
        let error = fetch(&net, &request, &work.join("part-0"), &options).await;
        let failure = Failure::from(error.unwrap_err());
        assert_eq!(failure.kind, FailureKind::Disk);
        assert_eq!(failure.facts.disk, Some(DiskProblem::Full { room: None }));
        assert_eq!(
            failure.message,
            format!(
                "not enough space on the disk that {} is on; free up some and try again",
                folder.display()
            )
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_limit_keeps_the_time_it_ends_at() {
        let hour = Some(Duration::from_secs(3600));
        let answer = |code, retry_after| NetError::Status {
            status: StatusCode::from_u16(code).unwrap(),
            url: Box::new(Url::parse("https://files.example/a").unwrap()),
            retry_after,
        };
        let now = in_unix_seconds(Duration::ZERO);
        let left = |failure: &Failure| failure.facts.retry_at.map(|at| at - now);
        let engine = |wait, answer| Failure::from(EngineError::RateLimited { wait, answer });
        for failure in [
            engine(hour, answer(429, hour)),
            // The time that is left, and not what the server said at first.
            engine(hour, answer(503, Some(Duration::from_secs(4000)))),
            StreamError::RateLimited {
                wait: hour,
                answer: answer(429, hour),
            }
            .into(),
            ExtractError::Net(answer(429, hour)).into(),
            ExtractError::Net(answer(503, hour)).into(),
        ] {
            assert!(failure.message.starts_with("files.example is "));
            assert_eq!(failure.kind, FailureKind::RateLimited);
            assert!((3600..3660).contains(&left(&failure).unwrap()));
            let written = serde_json::to_string(&failure.facts).unwrap();
            let read: FailureFacts = serde_json::from_str(&written).unwrap();
            assert_eq!(read, failure.facts);
        }

        // A wait that is over was none, and one that no clock holds is long.
        for none in [
            engine(None, answer(429, Some(Duration::from_secs(2)))),
            ExtractError::Net(answer(429, Some(Duration::ZERO))).into(),
            // Sat out, and it did not help.
            ExtractError::Net(answer(503, Some(Duration::from_secs(20)))).into(),
            ExtractError::Net(answer(429, None)).into(),
            // Not about how often the server is asked.
            ExtractError::Net(answer(404, hour)).into(),
        ] {
            assert_eq!(none.facts.retry_at, None);
        }
        let endless = engine(Some(Duration::MAX), answer(429, Some(Duration::MAX)));
        assert!(left(&endless).unwrap() > 300 * 24 * 3600);
        // What an older version wrote says nothing about it.
        let old: FailureFacts = serde_json::from_str(r#"{"status":429}"#).unwrap();
        assert_eq!(old.retry_at, None);
    }

    #[test]
    fn the_words_of_an_older_version_give_what_they_are_sure_of() {
        use FailureKind as K;
        let read = FailureFacts::from_old_words;
        let nothing = FailureFacts::default();
        let words = "server returned 404 Not Found for https://a.example/server/500";
        assert_eq!(read(K::Server, words).status, Some(404));
        assert_eq!(read(K::Other, words), nothing);
        let words = "server returned 429 Too Many Requests for https://a.example/";
        assert_eq!(read(K::RateLimited, words).status, Some(429));
        let words = "server error: wrong Content-Range";
        assert_eq!(read(K::Server, words), nothing);

        let disk = |code| {
            // As the system words it.
            let e = io::Error::from_raw_os_error(code);
            read(K::Disk, &format!("disk error: {e}")).disk
        };
        let codes = if cfg!(windows) {
            [112, 5, 3]
        } else {
            [28, 13, 2]
        };
        let full = Some(DiskProblem::Full { room: None });
        assert_eq!(codes.map(disk), [full, None, None]);
        assert_eq!(read(K::Disk, "that name is taken"), nothing);

        let page = "site: unexpected response from the site (no data); the extractor may need an \
                    update";
        assert!(read(K::Internal, page).page_not_understood);
        assert_eq!(read(K::Internal, CRASHED), nothing);
        let list = "this list has 10001 items, and one link can't become more than 10000 downloads";
        assert!(read(K::Unsupported, list).list_too_long);
        assert_eq!(read(K::Unsupported, "this link isn't supported"), nothing);
    }

    #[test]
    fn a_kind_that_is_not_handled_has_a_name_and_what_to_do_instead() {
        let hint = "open a file and copy its link";
        let named = ExtractError::NotSupported("Photo posts");
        let hinted = ExtractError::NotSupported("Folders; open a file and copy its link");
        let elsewhere = ExtractError::Elsewhere(Box::new(Elsewhere {
            link: url(),
            to: Url::parse("https://b.example/").unwrap(),
            error: ExtractError::NotSupported("Folders; open a file and copy its link"),
        }));
        for (error, name, instead) in [
            (named, "Photo posts", None),
            (hinted, "Folders", Some(hint)),
            (elsewhere, "Folders", Some(hint)),
        ] {
            let failure = Failure::from(error);
            let facts = &failure.facts;
            assert_eq!(facts.not_handled.as_deref(), Some(name));
            assert_eq!(facts.instead.as_deref(), instead);
            // An older version saved the words alone.
            let old = FailureFacts::from_old_words(failure.kind, &failure.message);
            assert_eq!(old, *facts, "{}", failure.message);
        }
    }

    #[tokio::test]
    async fn a_crashed_engine_task_is_an_internal_failure() {
        let crashed = tokio::spawn(async { panic!("made up for this test") })
            .await
            .unwrap_err();
        let error = EngineError::Io(std::io::Error::other(crashed));
        let failure = Failure::from(error);
        assert_eq!(failure.kind, FailureKind::Internal);
        assert_eq!(failure.message, CRASHED);
    }

    #[test]
    fn kinds_are_stored_by_name_and_unknown_ones_read_as_other() {
        let json = serde_json::to_string(&FailureKind::SignInNeeded).unwrap();
        assert_eq!(json, r#""sign_in_needed""#);
        let read = |s: &str| serde_json::from_str::<FailureKind>(s).unwrap();
        assert_eq!(read(r#""format_gone""#), FailureKind::FormatGone);
        assert_eq!(read(r#""from_a_newer_version""#), FailureKind::Other);
    }
}
