//! What a download is asked for, and how it can end.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use super::ResumeState;
#[cfg(doc)]
use super::{DownloadControl, DownloadHandle, Engine};
#[cfg(doc)]
use crate::EngineError;
use crate::{ProbeInfo, RateLimiter, Source};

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
