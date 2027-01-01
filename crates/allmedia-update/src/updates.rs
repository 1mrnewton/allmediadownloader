use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use allmedia_net::{Net, Url, shown};
use allmedia_signed::{Kind, MAX_LEN, PublicKey, verify};
use tracing::{debug, info, warn};

use crate::{
    Error, Manifest, OsVersion, Package, System, Version,
    folder::{Folder, Note, failed, is_intact, remove},
    install::{image, tools::Real},
    link::may_fetch,
};

/// Where updates come from, who may sign them and for whom they are.
#[derive(Clone)]
pub struct Config {
    pub net: Net,
    /// A folder for this crate alone, in a place only the user can write to.
    /// Made when there is something to put in it.
    pub folder: PathBuf,
    /// The version that is running.
    pub version: Version,
    /// Where the signed manifest is. The first address that has a usable one
    /// counts; the others are asked only if it has not. `https` only; plain
    /// `http` works from a loopback address, for tests. Without any, updates
    /// are off.
    pub sources: Vec<Url>,
    /// Whose manifests are accepted. Without any, updates are off.
    pub keys: Vec<PublicKey>,
    /// Which file of a release is the right one. `None`: none is.
    pub system: Option<System>,
    /// The version of that system. `None`: unknown, and then a file that needs
    /// a certain one is not offered.
    pub os: Option<OsVersion>,
    /// How long the manifest may take from one address, all in all.
    pub timeout: Duration,
}

impl Config {
    /// For the system this program was built for, in the version it runs on.
    /// Without a source and without keys, so that updates are off.
    pub fn new(net: Net, folder: impl Into<PathBuf>, version: Version) -> Self {
        Self {
            net,
            folder: folder.into(),
            version,
            sources: Vec::new(),
            keys: Vec::new(),
            system: System::current(),
            os: OsVersion::current(),
            timeout: Duration::from_secs(60),
        }
    }
}

// By hand, because `Url` prints its query and login.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Taken apart, so that a new field can't be forgotten here.
        let Self {
            net,
            folder,
            version,
            sources,
            keys,
            system,
            os,
            timeout,
        } = self;
        let sources: Vec<_> = sources.iter().map(shown).collect();
        f.debug_struct("Config")
            .field("net", net)
            .field("folder", folder)
            .field("version", version)
            .field("sources", &sources)
            .field("keys", keys)
            .field("system", system)
            .field("os", os)
            .field("timeout", timeout)
            .finish()
    }
}

/// What a look at the manifest brought, if nothing went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Check {
    /// No source or no key is set. No request was made.
    Off,
    /// There is nothing newer than what is running.
    UpToDate,
    /// There is a newer version, for [`Updates::download`].
    Available(Release),
    /// There is a newer version, but this one is too old to go to it
    /// directly. People have to install it by hand.
    TooOld(News),
    /// There is a newer version, but it does not run here, for this reason.
    NotForThisSystem(News, Unfit),
}

/// Why a newer version does not run on this system.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unfit {
    /// There is no file for it.
    NoFile,
    /// The file is for later versions of the system.
    NeedsOs {
        min: OsVersion,
        /// The version there is. `None` if it can't be told.
        this: Option<OsVersion>,
    },
}

impl fmt::Display for Unfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFile => f.write_str("there is no file for this system"),
            Self::NeedsOs {
                min,
                this: Some(this),
            } => write!(
                f,
                "it needs version {min} of the system, and this is {this}"
            ),
            Self::NeedsOs { min, this: None } => write!(
                f,
                "it needs version {min} of the system, and which one this is can't be told"
            ),
        }
    }
}

/// What to tell people about a version.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct News {
    pub version: Version,
    /// When it came out, as `2026-12-25`.
    pub date: String,
    /// A page that says what is new. Always `https`.
    pub notes: Url,
}

impl fmt::Debug for News {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("News")
            .field("version", &self.version)
            .field("date", &self.date)
            .field("notes", &shown(&self.notes))
            .finish()
    }
}

/// A newer version that can be downloaded. Only [`Updates::check`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub(crate) news: News,
    pub(crate) package: Package,
    /// The number of the manifest it is from.
    pub(crate) serial: u64,
}

impl Release {
    pub fn news(&self) -> &News {
        &self.news
    }

    pub fn version(&self) -> &Version {
        &self.news.version
    }

    /// How many bytes there are to download.
    pub fn size(&self) -> u64 {
        self.package.size
    }
}

/// A whole file whose size and hash were found right a moment ago.
///
/// It holds nothing back: other calls go on as if it were not there, so it can
/// be kept for as long as a question to the user is open. But by then the file
/// may have been changed, or deleted by [`Updates::clean`] after a newer
/// manifest came. Before the file is used, ask [`Updates::ready`] again.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Ready {
    pub path: PathBuf,
    pub version: Version,
    pub(crate) news: News,
    /// What the manifest says of the file, so that it can be checked again
    /// when it is put in place.
    pub(crate) package: Package,
}

impl Ready {
    /// What the manifest tells people about it, known without a request.
    pub fn news(&self) -> &News {
        &self.news
    }
}

/// Finds, downloads and checks new versions. Cheap to clone; clones are the
/// same.
///
/// It does nothing by itself. [`Install`](crate::Install) puts in place what
/// [`Updates::ready`] gives out.
#[derive(Clone)]
pub struct Updates(pub(crate) Arc<Inner>);

pub(crate) struct Inner {
    pub(crate) config: Config,
    pub(crate) folder: Folder,
    /// The highest serial number this process has seen, should the note on
    /// the disk get lost.
    seen: Mutex<u64>,
}

impl fmt::Debug for Updates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Updates")
            .field("config", &self.0.config)
            .finish_non_exhaustive()
    }
}

impl Updates {
    /// Reads nothing yet and makes no request.
    pub fn new(config: Config) -> Self {
        Self(Arc::new(Inner {
            folder: Folder::new(config.folder.clone()),
            config,
            seen: Mutex::default(),
        }))
    }

    /// Fetches the manifest and says whether there is a newer version.
    ///
    /// Without a source or a key it does nothing. If no source has a manifest
    /// that can be used, the error is that of the first one.
    pub async fn check(&self) -> Result<Check, Error> {
        if self.0.is_off() {
            return Ok(Check::Off);
        }
        let mut first = None;
        for source in &self.0.config.sources {
            match self.ask(source).await {
                Ok(check) => return Ok(check),
                Err(e) => {
                    debug!(source = shown(source), error = %e, "no update manifest");
                    first.get_or_insert(e);
                }
            }
        }
        match first {
            Some(e) => Err(e),
            None => Ok(Check::Off),
        }
    }

    async fn ask(&self, source: &Url) -> Result<Check, Error> {
        let config = &self.0.config;
        if !may_fetch(source, source) {
            return Err(Error::Insecure(shown(source)));
        }
        let bytes = tokio::time::timeout(config.timeout, fetch(&config.net, source))
            .await
            .map_err(|_| Error::TimedOut(config.timeout))??;
        let check = self.on_disk(move |inner| inner.arrived(&bytes)).await?;
        if let Check::Available(Release { package, news, .. }) = &check {
            if !may_fetch(&package.url, source) {
                return Err(Error::Insecure(shown(&package.url)));
            }
            info!(version = %news.version, "there is an update");
        }
        Ok(check)
    }

    /// The file an earlier [`Updates::download`] left ready, also in an
    /// earlier run. Makes no request.
    ///
    /// All of the file is read and checked again, against the signed
    /// manifest. One that was changed is deleted. `None` as well if a newer
    /// manifest was seen since that says something else, or if this version
    /// is no longer older than the file.
    ///
    /// It holds up no other call, neither while it reads nor afterwards.
    pub async fn ready(&self) -> Result<Option<Ready>, Error> {
        self.on_disk(Inner::ready).await
    }

    /// Deletes every download except the one that [`Updates::ready`] gives
    /// out, or that [`Updates::download`] can go on with. Good to call after
    /// the start of a new version.
    ///
    /// [`Error::Busy`] while a download into the folder is going on.
    pub async fn clean(&self) -> Result<(), Error> {
        self.on_disk(Inner::clean).await
    }

    /// Runs `work`, which reads and writes files, where that holds up nothing
    /// else.
    pub(crate) async fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Inner) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let inner = self.0.clone();
        blocking(self.0.folder.path(), move || work(&inner)).await
    }
}

/// Runs `work` off the async threads. `path` is what an error is about if the
/// runtime ends before the work begins.
pub(crate) async fn blocking<T, E>(
    path: &Path,
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, E>
where
    T: Send + 'static,
    E: From<Error> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(e) => Err(failed(path)(io::Error::other(e)).into()),
    }
}

impl Inner {
    fn is_off(&self) -> bool {
        self.config.sources.is_empty() || self.config.keys.is_empty()
    }

    /// Deals with the bytes a source sent.
    fn arrived(&self, bytes: &[u8]) -> Result<Check, Error> {
        self.folder.create()?;
        // Until all is written: another process may have a newer one.
        let _hold = self.folder.hold_manifest()?;
        let old_note = self.folder.read_note();
        let kept = self.kept();
        let newest = self.newest(&old_note, kept.as_ref());
        let keys = &self.config.keys;
        let file = verify(bytes, Kind::Update, keys, newest)?;

        // It is genuine, so its number counts, whatever the rest of it says.
        *self.seen() = newest.max(file.serial());
        let mut note = old_note.clone();
        note.saw(file.key(), file.serial());
        if note != old_note {
            self.folder.write_note(&note)?;
        }
        let manifest = Manifest::parse(file.payload())?;
        if kept.is_none_or(|(_, kept)| kept != bytes) {
            self.folder.write_manifest(bytes)?;
        }
        Ok(self.compare(manifest, file.serial()))
    }

    /// The signed manifest in the folder and its number, if it is genuine.
    fn kept(&self) -> Option<(u64, Vec<u8>)> {
        let bytes = match self.folder.read_manifest() {
            Ok(bytes) => bytes?,
            Err(e) => {
                warn!(error = ?e, "the kept update manifest can't be read");
                return None;
            }
        };
        match verify(&bytes, Kind::Update, &self.config.keys, 0) {
            Ok(file) => Some((file.serial(), bytes)),
            Err(e) => {
                warn!(error = %e, "the kept update manifest is not used");
                None
            }
        }
    }

    /// The highest serial number that is known.
    fn newest(&self, note: &Note, kept: Option<&(u64, Vec<u8>)>) -> u64 {
        let kept = kept.map_or(0, |(serial, _)| *serial);
        let noted = note.newest(&self.config.keys);
        kept.max(noted).max(*self.seen())
    }

    /// Whether the newest manifest still offers `release`. It can be a later
    /// one than the release is from.
    ///
    /// Another process may be writing that manifest: its number is noted
    /// first, and in between the two files seem not to belong together. So
    /// this waits until both are written. The caller holds the lock on the
    /// downloads, or none.
    pub(crate) fn still_offers(&self, release: &Release) -> Result<bool, Error> {
        let _hold = self.folder.hold_manifest()?;
        let kept = self.kept();
        let newest = self.newest(&self.folder.read_note(), kept.as_ref());
        Ok(match kept {
            Some((serial, _)) if serial == newest => {
                let same = |offered: Release| {
                    offered.version() == release.version()
                        && offered.package.is_same_file(&release.package)
                };
                self.offered_by(kept, newest).is_some_and(same)
            }
            // The newest one can't be read, or the folder was emptied.
            _ => release.serial == newest,
        })
    }

    /// What the newest manifest offers, if it is the one in the folder. The
    /// caller holds the lock on the manifest.
    fn offered(&self) -> Option<Release> {
        if self.is_off() {
            return None;
        }
        let kept = self.kept();
        let newest = self.newest(&self.folder.read_note(), kept.as_ref());
        self.offered_by(kept, newest)
    }

    fn offered_by(&self, kept: Option<(u64, Vec<u8>)>, newest: u64) -> Option<Release> {
        let (_, bytes) = kept?;
        // Not the newest one: somebody put an old one back, or the newest
        // could not be used.
        let file = verify(&bytes, Kind::Update, &self.config.keys, newest).ok()?;
        let manifest = Manifest::parse(file.payload()).ok()?;
        match self.compare(manifest, file.serial()) {
            Check::Available(release) => Some(release),
            _ => None,
        }
    }

    /// What a manifest means for this version on this system.
    fn compare(&self, mut manifest: Manifest, serial: u64) -> Check {
        let ours = &self.config.version;
        if manifest.version <= *ours {
            return Check::UpToDate;
        }
        let system = self.config.system;
        let package = system.and_then(|system| manifest.files.remove(&system));
        let news = News {
            version: manifest.version,
            date: manifest.date,
            notes: manifest.notes,
        };
        let Some(package) = package else {
            return Check::NotForThisSystem(news, Unfit::NoFile);
        };
        let this = self.config.os;
        // First, because it can't be installed by hand here either.
        if let Some(min) = package.min_os
            && this.is_none_or(|this| this < min)
        {
            return Check::NotForThisSystem(news, Unfit::NeedsOs { min, this });
        }
        match manifest.direct_from {
            Some(from) if *ours < from => Check::TooOld(news),
            _ => Check::Available(Release {
                news,
                package,
                serial,
            }),
        }
    }

    fn ready(&self) -> Result<Option<Ready>, Error> {
        if self.is_off() || !self.folder.path().exists() {
            return Ok(None);
        }
        // As in `still_offers`, but not for longer than it takes to read two
        // small files.
        let hold = self.folder.hold_manifest()?;
        let offered = self.offered();
        drop(hold);
        let Some(release) = offered else {
            return Ok(None);
        };
        let path = self.folder.download(release.version(), &release.package);
        // Without the lock, as this takes a while for a large file: a whole
        // file is put in place in one step.
        match is_intact(&path, &release.package)? {
            None => Ok(None),
            Some(true) => Ok(Some(Ready {
                path,
                version: release.version().clone(),
                news: release.news.clone(),
                package: release.package.clone(),
            })),
            // To delete it takes the lock, and another look: it may have been
            // replaced by a good one meanwhile.
            Some(false) => match self.folder.hold_downloads()? {
                Some(_hold) => self.find(&release),
                None => Ok(None),
            },
        }
    }

    /// The whole file of `release`, if it is there. One that is not intact is
    /// deleted, so the caller holds the lock on the downloads.
    pub(crate) fn find(&self, release: &Release) -> Result<Option<Ready>, Error> {
        let path = self.folder.download(release.version(), &release.package);
        match is_intact(&path, &release.package)? {
            None => Ok(None),
            Some(true) => Ok(Some(Ready {
                path,
                version: release.version().clone(),
                news: release.news.clone(),
                package: release.package.clone(),
            })),
            Some(false) => {
                warn!(path = %path.display(), "the update was changed on the disk and is not used");
                remove(&path)?;
                Ok(None)
            }
        }
    }

    fn clean(&self) -> Result<(), Error> {
        if !self.folder.path().exists() {
            return Ok(());
        }
        let _downloads = self.folder.hold_downloads()?.ok_or(Error::Busy)?;
        image::tidy(&Real, self.folder.path())?;
        let _manifest = self.folder.hold_manifest()?;
        let keep = self.offered().map(|release| {
            let path = self.folder.download(release.version(), &release.package);
            [Folder::part(&path), path]
        });
        self.folder.clean(keep.as_ref().map_or(&[], |keep| keep))
    }

    /// What is behind this lock is whole at any time, also after a panic.
    fn seen(&self) -> MutexGuard<'_, u64> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn fetch(net: &Net, source: &Url) -> Result<Vec<u8>, Error> {
    let mut reply = net.send_builder_any(net.get(source.clone())).await?;
    if !may_fetch(reply.url(), source) {
        return Err(Error::Insecure(shown(reply.url())));
    }
    if let Some(refused) = reply.status_error() {
        return Err(refused.into());
    }
    if reply
        .content_length()
        .is_some_and(|len| len > MAX_LEN as u64)
    {
        return Err(Error::TooLarge);
    }
    let mut bytes = Vec::new();
    // `Content-Length` may be missing, and says nothing about a packed reply.
    while let Some(chunk) = reply.chunk().await? {
        if bytes.len() + chunk.len() > MAX_LEN {
            return Err(Error::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
