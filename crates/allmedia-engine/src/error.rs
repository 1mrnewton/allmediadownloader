use std::{
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
    time::Duration,
};

use allmedia_net::{Net, NetError, ProxyFailure, StatusCode, Url};

use crate::{limits::long_wait, probe::without_login};

/// Why a download stopped. Pausing is not an error; see `Outcome::Paused`.
#[derive(Debug)]
#[non_exhaustive]
pub enum EngineError {
    /// The HTTP layer failed. An error the engine reports names the address
    /// without a user name and password, also when a redirect named them.
    Net(NetError),
    /// The server wants fewer requests, or none for now: it said so with 429
    /// Too Many Requests, or asked with any temporary refusal for a longer wait
    /// than [`Net::sits_out`](allmedia_net::Net::sits_out) allows. What was
    /// downloaded is kept.
    RateLimited {
        /// How long the server wants to be left alone, from the moment of this
        /// error. Its own figure, or a year if that is longer still. `None` if
        /// it named no time, or only short ones that led to nothing.
        wait: Option<Duration>,
        /// What it answered, without a user name and password in the address.
        answer: NetError,
    },
    /// The disk failed: a file can't be opened, a disk was unplugged, and so
    /// on. See also [`EngineError::is_partial_file_gone`].
    Io(io::Error),
    /// The file doesn't fit on its disk. Noticed before the partial file is
    /// made, when the size is known, or by a write that failed because the
    /// disk filled up meanwhile. What was downloaded is kept, and a resume
    /// needs room only for the rest. Except from a server without ranges: a
    /// download from there can't be resumed, so its partial file is deleted.
    /// A [reserved](crate::reserve) one stays, because it keeps the path. It
    /// is emptied if the disk allows; a full APFS disk doesn't. Delete it
    /// when the download is given up.
    DiskFull {
        /// Bytes that have to be free for the download to go on: what is
        /// missing of the file, and a few megabytes that stay free.
        /// `needed - free` is what there is to clear, but use
        /// `saturating_sub`: after a failed write, `free` is looked up a
        /// moment later and can be the larger one.
        needed: u64,
        /// Bytes that are free ([`free_space`](crate::free_space)).
        free: u64,
    },
    /// The server broke the HTTP range contract (wrong `Content-Range`, a 200
    /// to a range request mid-download, a body shorter than promised, ...).
    Protocol(String),
    /// The server has no file at this link and says so: `204 No Content` or
    /// `205 Reset Content`. An empty file is something else, and is saved
    /// like any other.
    NoContent(StatusCode),
    /// The link stopped working (401/403/410) and the source couldn't give a
    /// fresh one, or three fresh ones didn't work either.
    LinkExpired,
    /// The server now has another file behind the link than the one this
    /// download started with (another size, ETag or date). Carrying on would
    /// mix two files, so the download stops; the text says what differed.
    /// Starting again from zero gets the new file.
    FileChanged(String),
    /// [`DownloadOptions::check`](crate::DownloadOptions::check) has turned
    /// the complete file down, for this reason. It is still under its partial
    /// name, and nothing at the destination was touched.
    Rejected(String),
    /// Another download is writing to the partial file at this path, in this
    /// process or in another one. Nothing in the file was changed and nothing
    /// was downloaded. Start again with another
    /// [`part_path`](crate::DownloadOptions::part_path), or when the other
    /// one is done.
    ///
    /// Not on Windows, and not on a file system without locks. There only
    /// [`reserve`](crate::reserve) keeps two downloads apart.
    PartialInUse(PathBuf),
}

impl EngineError {
    pub(crate) fn protocol(msg: impl Into<String>) -> Self {
        Self::Protocol(msg.into())
    }

    /// [`EngineError::NoContent`], if `status` says that.
    pub(crate) fn no_content(status: StatusCode) -> Result<(), Self> {
        match status {
            StatusCode::NO_CONTENT | StatusCode::RESET_CONTENT => Err(Self::NoContent(status)),
            _ => Ok(()),
        }
    }

    pub(crate) fn file_changed(what: impl Into<String>) -> Self {
        Self::FileChanged(what.into())
    }

    /// Whether the download failed because its partial file went away while
    /// it ran: it was moved or deleted, alone or with its folder, or its
    /// disk was unplugged.
    ///
    /// What was downloaded went with it, so don't tell the user that
    /// progress was kept. [`DownloadControl::resume_state`] still describes
    /// the bytes that were in the file, and its count is not zero. Passing
    /// it on is safe but only helps if the file comes back; otherwise the
    /// next run finds it missing and starts from zero, creating the folder
    /// again.
    ///
    /// Such an error is an [`EngineError::Io`] of the kind
    /// [`io::ErrorKind::NotFound`]. Other errors can be that too (the
    /// folder of the destination is missing, say), so ask this method
    /// rather than the kind.
    ///
    /// The download looks every now and then
    /// ([`DownloadOptions::sync_every`](crate::DownloadOptions::sync_every)),
    /// because most systems go on writing to a deleted file without
    /// complaint. It also ends like this if another file is at the path by
    /// then. That one is left as it is. On Windows it is only told by its
    /// length. A pause, or another error, that comes first says nothing about
    /// it: look whether the partial file is there before telling the user
    /// that progress was kept.
    ///
    /// [`DownloadControl::resume_state`]: crate::DownloadControl::resume_state
    pub fn is_partial_file_gone(&self) -> bool {
        matches!(self, Self::Io(e) if PartFileGone::is_in(e))
    }

    /// The error as the download ends with it: a server that wants fewer
    /// requests is not just one that answers with a status.
    pub(crate) fn into_ending(self, net: &Net) -> Self {
        match self {
            Self::Net(answer) => match long_wait(net, &answer) {
                wait @ Some(_) => Self::RateLimited { wait, answer },
                None if answer.status() == Some(StatusCode::TOO_MANY_REQUESTS) => {
                    Self::RateLimited { wait: None, answer }
                }
                None => Self::Net(answer),
            },
            other => other,
        }
    }

    /// The server is refusing more work from us right now (429 Too Many
    /// Requests, 503 Service Unavailable).
    pub(crate) fn is_overloaded(&self) -> bool {
        matches!(
            self,
            Self::Net(e) if matches!(
                e.status(),
                Some(StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE)
            )
        )
    }

    /// Worth retrying the same request after a pause.
    pub(crate) fn is_transient(&self) -> bool {
        match self {
            Self::Net(NetError::Transport(_)) => true,
            // It wants the same login the next time.
            Self::Net(NetError::Proxy { failure, .. }) => *failure != ProxyFailure::LoginRequired,
            Self::Net(e) => e
                .status()
                .is_some_and(allmedia_net::RetryPolicy::is_retryable_status),
            Self::Protocol(_) => true, // usually a dropped connection mid-body
            // Asking again can't bring the old file back.
            Self::RateLimited { .. }
            | Self::Io(_)
            | Self::DiskFull { .. }
            | Self::NoContent(_)
            | Self::LinkExpired
            | Self::FileChanged(_)
            | Self::Rejected(_)
            | Self::PartialInUse(_) => false,
        }
    }
}

/// The reason inside an [`EngineError::Io`] for which
/// [`EngineError::is_partial_file_gone`] is true.
#[derive(Debug)]
pub(crate) struct PartFileGone(PathBuf);

impl PartFileGone {
    pub(crate) fn error(path: &Path) -> io::Error {
        io::Error::new(io::ErrorKind::NotFound, Self(path.to_owned()))
    }

    /// Whether this is what is behind `e`.
    pub(crate) fn is_in(e: &io::Error) -> bool {
        e.get_ref().is_some_and(|e| e.is::<Self>())
    }
}

impl fmt::Display for PartFileGone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the partial file {} was moved or deleted during the download",
            self.0.display()
        )
    }
}

impl Error for PartFileGone {}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Net(e) => e.fmt(f),
            Self::RateLimited { answer, .. } => {
                let host = answer.url().and_then(Url::host_str);
                let host = host.unwrap_or("the server");
                match answer.status() {
                    Some(StatusCode::TOO_MANY_REQUESTS) | None => {
                        write!(f, "{host} is limiting downloads")
                    }
                    Some(status) => write!(f, "{host} is too busy for now (it answered {status})"),
                }
            }
            Self::Io(e) => write!(f, "disk error: {e}"),
            Self::DiskFull { needed, free } if free >= needed => {
                write!(f, "the disk says it is full, but has {} free", size(*free))
            }
            Self::DiskFull { needed, free } => write!(
                f,
                "not enough space on the disk: {} needed, {} free",
                size(*needed),
                size(*free)
            ),
            Self::Protocol(msg) => write!(f, "server error: {msg}"),
            Self::NoContent(status) => {
                write!(
                    f,
                    "the server has no file at this link (it answered {status})"
                )
            }
            Self::LinkExpired => f.write_str("the download link expired and couldn't be refreshed"),
            Self::FileChanged(what) => {
                write!(
                    f,
                    "the file changed on the server during the download: {what}"
                )
            }
            Self::Rejected(why) => write!(f, "the file can't be kept: {why}"),
            Self::PartialInUse(path) => write!(
                f,
                "another download is writing to the partial file {}",
                path.display()
            ),
        }
    }
}

/// A number of bytes for people, in units of 1024: `512 B`, `23.8 MB`.
fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = "B";
    for larger in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        // What would be written as "1024.0" belongs to the next unit.
        if value < 1023.95 {
            break;
        }
        value /= 1024.0;
        unit = larger;
    }
    match unit {
        "B" => format!("{bytes} B"),
        _ => format!("{value:.1} {unit}"),
    }
}

impl Error for EngineError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Net(e) | Self::RateLimited { answer: e, .. } => Some(e),
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for EngineError {
    /// Every network error of the engine comes through here, and leaves
    /// without a login in the address it names.
    fn from(e: NetError) -> Self {
        Self::Net(nameless(e))
    }
}

/// The same error, naming its address without a user name and password.
///
/// The engine never puts a login into an address it asks for (it sends an
/// `Authorization` header instead), but a server can: a redirect to
/// `https://user:password@host/file` is followed by the HTTP client, and
/// the error for that request names the address as the server wrote it. An
/// error ends up on screen and in logs, where a password has no business.
pub(crate) fn nameless(e: NetError) -> NetError {
    match e {
        NetError::Status {
            status,
            url,
            retry_after,
        } => NetError::Status {
            status,
            url: Box::new(without_login(&url)),
            retry_after,
        },
        NetError::NoHost(url) => NetError::NoHost(without_login(&url)),
        NetError::Transport(mut e) => {
            if let Some(url) = e.url_mut() {
                *url = without_login(url);
            }
            NetError::Transport(e)
        }
        other => other,
    }
}

impl From<io::Error> for EngineError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Why [`reserve`](crate::reserve) didn't get a path.
#[derive(Debug)]
#[non_exhaustive]
pub enum ReserveError {
    /// Something is there already: another download's partial file, most
    /// likely. Try the next name.
    Taken,
    /// The file can't be created there. Another name in the same folder
    /// won't help.
    Io(io::Error),
}

impl fmt::Display for ReserveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Taken => f.write_str("the path of the partial file is taken"),
            Self::Io(e) => write!(f, "couldn't create the partial file: {e}"),
        }
    }
}

impl Error for ReserveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Taken => None,
            Self::Io(e) => Some(e),
        }
    }
}

impl From<io::Error> for ReserveError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<ReserveError> for io::Error {
    fn from(e: ReserveError) -> Self {
        match e {
            ReserveError::Taken => Self::new(io::ErrorKind::AlreadyExists, e),
            ReserveError::Io(e) => e,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_error_names_its_address_without_the_login() {
        let url = |s: &str| allmedia_net::Url::parse(s).unwrap();
        let status = allmedia_net::StatusCode::FORBIDDEN;
        // No query: whether a message shows one is for `NetError` to decide.
        let from_server = "https://bob:hunter2@cdn.example/f";

        let refused = EngineError::from(NetError::Status {
            status,
            url: Box::new(url(from_server)),
            retry_after: None,
        });
        // Still the same error to the code that reacts to it.
        assert!(matches!(&refused, EngineError::Net(e) if e.is_link_expired()));

        let no_host = EngineError::from(NetError::NoHost(url(from_server)));
        for e in [refused, no_host] {
            let text = format!("{e} | {e:?}");
            assert!(text.contains("cdn.example/f"), "{text}");
            assert!(!text.contains("hunter2") && !text.contains("bob"), "{text}");
        }
    }

    #[test]
    fn a_proxy_is_tried_again_unless_it_wants_another_login() {
        for (failure, again) in [
            (ProxyFailure::Unreachable, true),
            (ProxyFailure::Refused, true),
            (ProxyFailure::TimedOut, true),
            (ProxyFailure::LoginRequired, false),
        ] {
            let e = EngineError::from(NetError::Proxy {
                failure,
                proxy: Box::new("http://proxy.example:3128".parse().unwrap()),
                source: None,
            });
            assert_eq!(e.is_transient(), again, "{e}");
        }
    }

    #[test]
    fn a_full_disk_names_both_numbers() {
        let e = EngineError::DiskFull {
            needed: 10 << 40,
            free: 117 << 30,
        };
        assert!(!e.is_transient());
        assert_eq!(
            e.to_string(),
            "not enough space on the disk: 10.0 TB needed, 117.0 GB free"
        );
        let freed_since = EngineError::DiskFull {
            needed: 5 << 20,
            free: 9 << 20,
        };
        assert_eq!(
            freed_since.to_string(),
            "the disk says it is full, but has 9.0 MB free"
        );
    }

    #[test]
    fn sizes_move_to_the_next_unit_in_time() {
        let cases = [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            ((1 << 20) - 1, "1.0 MB"),
            (62_914_560, "60.0 MB"),
            (u64::MAX, "16.0 EB"),
        ];
        for (bytes, text) in cases {
            assert_eq!(size(bytes), text);
        }
    }

    #[test]
    fn a_missing_partial_file_is_told_from_other_missing_files() {
        let gone = EngineError::from(PartFileGone::error(Path::new("/d/a.bin.part")));
        assert!(gone.is_partial_file_gone());
        assert!(!gone.is_transient());
        assert_eq!(
            gone.to_string(),
            "disk error: the partial file /d/a.bin.part was moved or deleted during the download"
        );
        let other = EngineError::from(io::Error::from(io::ErrorKind::NotFound));
        assert!(!other.is_partial_file_gone());
        assert!(!EngineError::LinkExpired.is_partial_file_gone());
    }

    #[test]
    fn a_changed_file_is_not_retried_and_says_so() {
        let e = EngineError::file_changed("size was 10 bytes, is now 12");
        assert!(!e.is_transient());
        assert!(!e.is_overloaded());
        assert_eq!(
            e.to_string(),
            "the file changed on the server during the download: size was 10 bytes, is now 12"
        );
    }
}
