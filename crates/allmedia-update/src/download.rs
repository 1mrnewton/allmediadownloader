use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    pin::{Pin, pin},
    sync::{Arc, Mutex, PoisonError},
};

use allmedia_files::replace;
use allmedia_net::{
    NetResponse, StatusCode, Url,
    header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE},
    shown,
};
use tracing::{debug, info};

use crate::{
    Error, Package, Ready, Release, Updates,
    folder::{Folder, Hold, failed, for_owner_only, remove},
    link::may_fetch,
    sha256::Hasher,
    updates::Inner,
};

/// Bytes gathered before each write to the disk.
const WRITE_BUFFER: usize = 256 * 1024;

impl Updates {
    /// Downloads the file of a release and checks it. If it is there already,
    /// no request is made.
    ///
    /// `progress` is told how many of [`Release::size`] bytes there are, at
    /// the start and after each piece. `cancel` stops the download when it
    /// ends; [`std::future::pending`] never does.
    ///
    /// After [`Error::Cancelled`], a connection that broke off or a full disk
    /// the part that arrived stays, and the next call goes on from there. It
    /// is not tried again by itself beyond what `allmedia-net` does before
    /// the first byte. A file that is too long or has the wrong hash is
    /// deleted, and so is one that was sent from the start, ended too early
    /// and never said how long it is.
    ///
    /// Whether the newest manifest still offers the release is looked at
    /// before the first byte and again after the last. If not, the error is
    /// [`Error::Replaced`], and [`Updates::check`] says what is offered now.
    ///
    /// One download into the folder goes on at a time, across all processes.
    /// If the future is dropped, a write that is under way still ends, and
    /// for that moment the next call gets [`Error::Busy`].
    pub async fn download(
        &self,
        release: &Release,
        mut progress: impl FnMut(u64),
        cancel: impl Future<Output = ()>,
    ) -> Result<Ready, Error> {
        let mut cancel = pin!(cancel);
        let start = {
            let release = release.clone();
            self.on_disk(move |inner| inner.start(&release)).await?
        };
        let mut part = match start {
            Start::Ready(ready) => {
                progress(release.size());
                return Ok(ready);
            }
            Start::Part(file) => Part {
                updates: self,
                useless: false,
                len: file.len,
                file: Arc::new(Mutex::new(Some(file))),
                buffer: Vec::new(),
            },
        };
        progress(part.len);

        if part.len < release.size() {
            let received = self
                .receive(&release.package, &mut part, &mut progress, cancel.as_mut())
                .await;
            match received {
                Ok(()) => {}
                Err(e) if part.useless => {
                    part.discard().await?;
                    return Err(e);
                }
                Err(e @ (Error::Net(_) | Error::Cancelled)) => {
                    // What arrived is good to go on from. If it can't be
                    // written, a little less is.
                    if let Err(e) = part.flush().await {
                        debug!(error = %e, "the end of a partial update is lost");
                    }
                    return Err(e);
                }
                Err(e) => return Err(e),
            }
        }
        let path = part.finish(release).await?;
        info!(version = %release.version(), "an update is ready");
        Ok(Ready {
            path,
            version: release.version().clone(),
            package: release.package.clone(),
        })
    }

    /// Fetches what is missing of the file.
    async fn receive(
        &self,
        package: &Package,
        part: &mut Part<'_>,
        progress: &mut impl FnMut(u64),
        mut cancel: Pin<&mut impl Future<Output = ()>>,
    ) -> Result<(), Error> {
        let mut reply = unless(cancel.as_mut(), self.request(package, part.len)).await??;
        if part.len > 0 && !continues(&reply, part.len, package.size) {
            if matches!(
                reply.status(),
                StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE
            ) {
                debug!("the server can't go on with this update, so it starts anew");
                drop(reply);
                reply = unless(cancel.as_mut(), self.request(package, 0)).await??;
            }
            whole(&reply, package)?;
            // Not before: a page of an airport's network in place of the file
            // is no reason to lose what is there.
            part.restart().await?;
            progress(0);
        } else if part.len == 0 {
            whole(&reply, package)?;
        }
        let from_the_start = part.len == 0;

        while let Some(chunk) = unless(cancel.as_mut(), reply.chunk()).await?? {
            let missing = package.size - part.len;
            if chunk.len() as u64 > missing {
                part.useless = true;
                return Err(Error::WrongSize {
                    expected: package.size,
                    found: None,
                });
            }
            part.push(&chunk).await?;
            progress(part.len);
        }
        if part.len < package.size {
            // The server never said how much there is, and hung up. If it
            // went on with the part, it is this file and the connection was
            // lost. Otherwise it may be another page in place of the file,
            // and a part of that would never become right.
            part.useless = from_the_start;
            let found = Some(part.len);
            if !part.useless {
                part.flush().await?;
            }
            return Err(Error::WrongSize {
                expected: package.size,
                found,
            });
        }
        Ok(())
    }

    /// Asks for the file from byte `from` on. The reply may have any status.
    async fn request(&self, package: &Package, from: u64) -> Result<NetResponse, Error> {
        let net = &self.0.config.net;
        // The bytes are counted and hashed as they are published.
        let mut request = net
            .get(package.url.clone())
            .header(ACCEPT_ENCODING, "identity");
        if from > 0 {
            request = request.header(RANGE, format!("bytes={from}-"));
        }
        let reply = net.send_builder_any(request).await?;
        allowed(reply.url(), &package.url)?;
        Ok(reply)
    }
}

fn allowed(url: &Url, source: &Url) -> Result<(), Error> {
    match may_fetch(url, source) {
        true => Ok(()),
        false => Err(Error::Insecure(shown(url))),
    }
}

/// Whether `reply` has the bytes from `from` on of a file of `size` bytes.
fn continues(reply: &NetResponse, from: u64, size: u64) -> bool {
    let range = reply.headers().get(CONTENT_RANGE);
    reply.status() == StatusCode::PARTIAL_CONTENT
        && range
            .and_then(|range| range.to_str().ok())
            .is_some_and(|range| is_rest(range, from, size))
}

/// Whether a `Content-Range` such as `bytes 5-9/10` goes from `from` to the
/// end of a file of `size` bytes.
fn is_rest(range: &str, from: u64, size: u64) -> bool {
    let read = || {
        let (range, total) = range.trim().strip_prefix("bytes ")?.split_once('/')?;
        let (first, last) = range.split_once('-')?;
        let ours = |text: &str, number: u64| text.trim().parse() == Ok(number);
        let total_fits = total.trim() == "*" || ours(total, size);
        Some(ours(first, from) && ours(last, size - 1) && total_fits)
    };
    read().unwrap_or(false)
}

/// Fails if `reply` is a refusal, or announces a file of another size.
fn whole(reply: &NetResponse, package: &Package) -> Result<(), Error> {
    if let Some(refused) = reply.status_error() {
        return Err(refused.into());
    }
    match reply.content_length() {
        Some(len) if len != package.size => Err(Error::WrongSize {
            expected: package.size,
            found: Some(len),
        }),
        _ => Ok(()),
    }
}

/// Waits for `work`, or stops waiting when `cancel` ends.
async fn unless<T>(
    cancel: Pin<&mut impl Future<Output = ()>>,
    work: impl Future<Output = T>,
) -> Result<T, Error> {
    tokio::select! {
        biased;
        () = cancel => Err(Error::Cancelled),
        done = work => Ok(done),
    }
}

/// What there is when a download begins.
enum Start {
    Ready(Ready),
    Part(PartFile),
}

impl Inner {
    fn start(&self, release: &Release) -> Result<Start, Error> {
        self.folder.create()?;
        let hold = self.folder.hold_downloads()?.ok_or(Error::Busy)?;
        if !self.still_offers(release)? {
            // `ready` would not give it out.
            return Err(Error::Replaced);
        }
        if let Some(ready) = self.find(release)? {
            return Ok(Start::Ready(ready));
        }
        let download = self.folder.download(release.version(), &release.package);
        let path = Folder::part(&download);
        let part = PartFile::open(&path, &release.package, hold);
        part.map(Start::Part).map_err(failed(&path))
    }
}

/// The partial file as the disk work sees it.
struct PartFile {
    path: PathBuf,
    file: File,
    /// How much of it is written.
    len: u64,
    /// The sum of that much.
    hasher: Hasher,
    /// Given back when all work on the file has ended, also if nobody waits
    /// for that work any more.
    hold: Hold,
}

impl PartFile {
    fn open(path: &Path, package: &Package, hold: Hold) -> io::Result<Self> {
        let mut options = File::options();
        options.create(true).truncate(false).read(true).write(true);
        let mut part = Self {
            path: path.to_owned(),
            file: for_owner_only(&mut options).open(path)?,
            len: 0,
            hasher: Hasher::new(),
            hold,
        };
        if part.file.metadata()?.len() <= package.size {
            // This leaves the place to write at at the end.
            part.len = part.hasher.read(&mut part.file)?;
        }
        // Whole, and yet not in place: either only that is missing, or it is
        // not what it should be.
        let good = part.len < package.size
            || (part.len == package.size && part.hasher.clone().finish() == package.sha256);
        if !good || part.len == 0 {
            part.restart()?;
        }
        Ok(part)
    }

    fn restart(&mut self) -> io::Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.len = 0;
        self.hasher = Hasher::new();
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)?;
        self.hasher.update(bytes);
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Puts the file in place if it is the right one and still wanted, and
    /// deletes it if not.
    fn finish(self, inner: &Inner, release: &Release, download: &Path) -> Result<(), Error> {
        let Self {
            path,
            file,
            hasher,
            hold,
            ..
        } = self;
        let wrong = if hasher.finish() != release.package.sha256 {
            Some(Error::WrongHash)
        } else if !inner.still_offers(release)? {
            Some(Error::Replaced)
        } else {
            None
        };
        if let Some(wrong) = wrong {
            drop(file);
            remove(&path)?;
            return Err(wrong);
        }
        file.sync_all().map_err(failed(&path))?;
        drop(file);
        // A virus scanner may be looking at the new program right now.
        replace::rename(&path, download).map_err(failed(download))?;
        drop(hold);
        Ok(())
    }
}

/// The partial file as the transfer sees it.
struct Part<'a> {
    updates: &'a Updates,
    /// `None` once it is finished. The disk work has a share of it, so that
    /// it ends properly if the transfer is dropped.
    file: Arc<Mutex<Option<PartFile>>>,
    /// Nothing can go on from it, so it is to be deleted.
    useless: bool,
    /// Arrived, and not written yet.
    buffer: Vec<u8>,
    /// How much there is, with the buffer.
    len: u64,
}

impl Part<'_> {
    async fn push(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.buffer.extend_from_slice(chunk);
        self.len += chunk.len() as u64;
        if self.buffer.len() >= WRITE_BUFFER {
            self.flush().await?;
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), Error> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let buffer = std::mem::take(&mut self.buffer);
        self.run(move |file| file.write(&buffer)).await
    }

    async fn restart(&mut self) -> Result<(), Error> {
        self.buffer.clear();
        self.len = 0;
        self.run(PartFile::restart).await
    }

    async fn run(
        &self,
        work: impl FnOnce(&mut PartFile) -> io::Result<()> + Send + 'static,
    ) -> Result<(), Error> {
        let file = self.file.clone();
        let work = move |_: &Inner| {
            let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
            match &mut *file {
                Some(file) => work(file).map_err(|e| failed(&file.path)(e)),
                None => Ok(()),
            }
        };
        self.updates.on_disk(work).await
    }

    async fn discard(self) -> Result<(), Error> {
        let file = self.file;
        let work = move |_: &Inner| match take(&file) {
            Some(PartFile {
                path, file, hold, ..
            }) => {
                drop(file);
                let removed = remove(&path);
                drop(hold);
                removed
            }
            None => Ok(()),
        };
        self.updates.on_disk(work).await
    }

    async fn finish(mut self, release: &Release) -> Result<PathBuf, Error> {
        self.flush().await?;
        let (file, release) = (self.file, release.clone());
        let work = move |inner: &Inner| {
            let download = inner.folder.download(release.version(), &release.package);
            if let Some(file) = take(&file) {
                file.finish(inner, &release, &download)?;
            }
            Ok(download)
        };
        self.updates.on_disk(work).await
    }
}

fn take(file: &Mutex<Option<PartFile>>) -> Option<PartFile> {
    file.lock().unwrap_or_else(PoisonError::into_inner).take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_rest_of_the_same_file_is_added() {
        for range in ["bytes 4-9/10", "bytes 4-9/*", " bytes 4-9/10 "] {
            assert!(is_rest(range, 4, 10), "{range}");
        }
        for range in [
            "",
            "bytes",
            "bytes */10",
            "4-9/10",
            "bytes 0-9/10",
            "bytes 5-9/10",
            "bytes 4-8/10",
            "bytes 4-9/11",
            "bytes 4-10/11",
            "bytes 4-/10",
            "items 4-9/10",
        ] {
            assert!(!is_rest(range, 4, 10), "{range}");
        }
    }
}
