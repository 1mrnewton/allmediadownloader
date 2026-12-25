use std::{
    fmt, io,
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use allmedia_extract::PatchSet;
use allmedia_net::{
    Net, StatusCode, Url,
    header::{ETAG, HeaderValue, IF_NONE_MATCH},
    shown,
};
use allmedia_signed::{KeyId, Kind, MAX_LEN, PublicKey, verify};
use tracing::{debug, info};

use crate::{
    Error, Payload, Version,
    cache::{Cache, Held, Note},
};

/// An ETag longer than this is not worth keeping.
const MAX_ETAG: usize = 256;

/// Where patches come from and who may sign them.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where the signed file is. It has to be `https`; plain `http` works from
    /// a loopback address only, for tests. `None`: nothing is fetched.
    pub source: Option<Url>,
    /// Whose files are accepted. Without any, there is nothing to fetch or
    /// load, and nothing is.
    pub keys: Vec<PublicKey>,
    /// The folder of the cache. Made when there is something to put in it.
    pub folder: PathBuf,
    /// The version of this app, for files that are for some versions only.
    pub app_version: Version,
    pub net: Net,
    /// How long one fetch may take, all in all.
    pub timeout: Duration,
}

impl Config {
    /// Without a source and without keys, so that patches are off.
    pub fn new(net: Net, folder: impl Into<PathBuf>, app_version: Version) -> Self {
        Self {
            source: None,
            keys: Vec::new(),
            folder: folder.into(),
            app_version,
            net,
            timeout: Duration::from_secs(60),
        }
    }
}

/// How a refresh went, if nothing went wrong.
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub enum Refresh {
    /// No source or no key is set. No request was made.
    Off,
    /// The values in use are the ones that are published.
    NothingNew,
    /// What is published is for other versions of the app. The values in use
    /// stay in use.
    NotForThisVersion { serial: u64 },
    /// The values to use from now on.
    New(Arc<PatchSet>),
}

/// The patches in use, and the way to newer ones. Cheap to clone; clones are
/// the same patches.
///
/// It does nothing by itself: the caller says when to load and to refresh.
#[derive(Clone)]
pub struct Patches(Arc<Inner>);

struct Inner {
    config: Config,
    /// Held while the files of the cache are read and written.
    cache: Mutex<Cache>,
    current: Mutex<Current>,
    /// Held for the time of a refresh, so that there is one at a time.
    turn: tokio::sync::Mutex<()>,
}

/// The values in use and the number of their file.
#[derive(Debug, Default, Clone, PartialEq)]
struct Current {
    serial: Option<u64>,
    values: Arc<PatchSet>,
}

/// A signed file that passed every check.
struct Checked {
    bytes: Vec<u8>,
    serial: u64,
    key: KeyId,
    payload: Payload,
}

impl fmt::Debug for Patches {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Patches")
            .field("config", &self.0.config)
            .field("current", &*lock(&self.0.current))
            .finish_non_exhaustive()
    }
}

impl Patches {
    /// Reads nothing yet. The values in use are none, which leaves every
    /// extractor with its defaults.
    pub fn new(config: Config) -> Self {
        Self(Arc::new(Inner {
            cache: Mutex::new(Cache::new(config.folder.clone())),
            config,
            current: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        }))
    }

    /// The values in use.
    pub fn current(&self) -> Arc<PatchSet> {
        lock(&self.0.current).values.clone()
    }

    /// The serial number of the file the values in use are from.
    pub fn serial(&self) -> Option<u64> {
        lock(&self.0.current).serial
    }

    /// Takes the values an earlier [`Patches::refresh`] left in the cache into
    /// use, for the start of the app. Makes no request.
    ///
    /// The file is checked again as if it had just arrived. `None` means that
    /// there is none for this version of the app. After an error the values in
    /// use are the same as before, and the next refresh puts the cache right.
    ///
    /// Reads two small files, and blocks for that long.
    pub fn load_cached(&self) -> Result<Option<Arc<PatchSet>>, Error> {
        let inner = &*self.0;
        if inner.config.keys.is_empty() {
            return Ok(None);
        }
        let cache = lock(&inner.cache);
        let Some(file) = inner.cached(&cache, &cache.read_note())? else {
            return Ok(None);
        };
        if !file.payload.is_for(inner.config.app_version) {
            debug!(
                serial = file.serial,
                "cached patches are for other versions"
            );
            return Ok(None);
        }
        inner.take_into_use(file);
        Ok(Some(self.current()))
    }

    /// Fetches the published file and, if it is newer, puts it in the cache
    /// and takes its values into use.
    ///
    /// Whatever goes wrong, the values in use stay in use and the cached file
    /// stays as it is. Without a source or a key this does nothing.
    pub async fn refresh(&self) -> Result<Refresh, Error> {
        let config = &self.0.config;
        let Some(source) = config.source.clone().filter(|_| !config.keys.is_empty()) else {
            return Ok(Refresh::Off);
        };
        if !may_fetch(&source, &source) {
            return Err(Error::Insecure(shown(&source)));
        }
        let _turn = self.0.turn.lock().await;

        let from = shown(&source);
        let known = self.on_disk(move |inner| inner.known(&from)).await?;
        let etag = known.as_ref().map(|(_, etag)| etag);
        let reply = tokio::time::timeout(config.timeout, fetch(&config.net, &source, etag))
            .await
            .map_err(|_| Error::TimedOut(config.timeout))??;
        let (bytes, etag) = match (reply, known) {
            (Reply::File { bytes, etag }, _) => (bytes, etag),
            (Reply::NotModified, Some((bytes, etag))) => (bytes, Some(etag)),
            // `fetch` tells this only if it was given an ETag.
            (Reply::NotModified, None) => return Ok(Refresh::NothingNew),
        };
        self.on_disk(move |inner| inner.arrived(bytes, shown(&source), etag))
            .await?
    }

    /// Runs `work`, which reads and writes files, where that holds up nothing
    /// else.
    async fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Inner) -> T + Send + 'static,
    ) -> Result<T, Error> {
        let inner = self.0.clone();
        match tokio::task::spawn_blocking(move || work(&inner)).await {
            Ok(done) => Ok(done),
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            // The runtime is shutting down.
            Err(e) => Err(Error::Cache {
                path: self.0.config.folder.clone(),
                source: io::Error::other(e),
            }),
        }
    }
}

impl Inner {
    /// Checks a signed file: signature, kind, serial number and content.
    fn check(&self, bytes: Vec<u8>, min_serial: u64) -> Result<Checked, Error> {
        let file = verify(&bytes, Kind::Patches, &self.config.keys, min_serial)?;
        let payload = Payload::parse(file.payload())?;
        let (serial, key) = (file.serial(), file.key());
        Ok(Checked {
            bytes,
            serial,
            key,
            payload,
        })
    }

    /// The file in the cache. One that is older than the note says, or than
    /// the values in use, was put there by somebody else and is refused.
    fn cached(&self, cache: &Cache, note: &Note) -> Result<Option<Checked>, Error> {
        let Some(bytes) = cache.read_signed()? else {
            return Ok(None);
        };
        let noted = note.held.as_ref().map_or(0, |held| held.serial);
        let in_use = lock(&self.current).serial.unwrap_or(0);
        self.check(bytes, noted.max(in_use)).map(Some)
    }

    /// The cached file and its ETag, if a server that says "not modified"
    /// about it would settle the matter.
    fn known(&self, source: &str) -> Option<(Vec<u8>, HeaderValue)> {
        let cache = lock(&self.cache);
        let note = cache.read_note();
        let file = self.cached(&cache, &note).ok()??;
        let held = note.held?;
        let same = held.serial == file.serial && held.source == source;
        // It may have been fetched by another version of the app.
        if !same || !file.payload.is_for(self.config.app_version) {
            return None;
        }
        let etag = HeaderValue::try_from(held.etag?).ok()?;
        Some((file.bytes, etag))
    }

    /// Deals with a file that came from `source`.
    fn arrived(
        &self,
        bytes: Vec<u8>,
        source: String,
        etag: Option<HeaderValue>,
    ) -> Result<Refresh, Error> {
        let cache = lock(&self.cache);
        // Read again: another process may have been here since the request.
        let old_note = cache.read_note();
        let cached = self.cached(&cache, &old_note).ok().flatten();
        let newest = [
            Some(old_note.newest(&self.config.keys)),
            cached.as_ref().map(|file| file.serial),
            lock(&self.current).serial,
        ];
        let file = self.check(bytes, newest.into_iter().flatten().max().unwrap_or(0))?;

        let mut note = old_note.clone();
        note.saw(file.key, file.serial);
        let for_us = file.payload.is_for(self.config.app_version);
        if for_us {
            note.held = Some(Held {
                serial: file.serial,
                source,
                etag: etag
                    .and_then(|etag| etag.to_str().ok().map(str::to_owned))
                    .filter(|etag| etag.len() <= MAX_ETAG),
            });
            // The file before the note: should there be no time for the note,
            // a file that is newer than it says is fine, but not an older one.
            if cached.is_none_or(|cached| cached.bytes != file.bytes) {
                cache.write_signed(&file.bytes)?;
            }
        }
        if note != old_note {
            cache.write_note(&note)?;
        }

        let serial = file.serial;
        if !for_us {
            debug!(serial, "the published patches are for other versions");
            return Ok(Refresh::NotForThisVersion { serial });
        }
        if !self.take_into_use(file) {
            return Ok(Refresh::NothingNew);
        }
        info!(serial, "new patches");
        Ok(Refresh::New(lock(&self.current).values.clone()))
    }

    /// Whether that changed anything.
    fn take_into_use(&self, file: Checked) -> bool {
        let new = Current {
            serial: Some(file.serial),
            values: Arc::new(file.payload.into_patches()),
        };
        let mut current = lock(&self.current);
        let changed = *current != new;
        if changed {
            *current = new;
        }
        changed
    }
}

enum Reply {
    File {
        bytes: Vec<u8>,
        etag: Option<HeaderValue>,
    },
    /// Only for a request with an ETag.
    NotModified,
}

async fn fetch(net: &Net, source: &Url, known: Option<&HeaderValue>) -> Result<Reply, Error> {
    let mut request = net.get(source.clone());
    if let Some(etag) = known {
        request = request.header(IF_NONE_MATCH, etag);
    }
    let mut reply = net.send_builder_any(request).await?;
    if !may_fetch(reply.url(), source) {
        return Err(Error::Insecure(shown(reply.url())));
    }
    if known.is_some() && reply.status() == StatusCode::NOT_MODIFIED {
        return Ok(Reply::NotModified);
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
    let etag = reply.headers().get(ETAG).cloned();
    let mut bytes = Vec::new();
    // `Content-Length` may be missing, and says nothing about a packed reply.
    while let Some(chunk) = reply.chunk().await? {
        if bytes.len() + chunk.len() > MAX_LEN {
            return Err(Error::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Reply::File { bytes, etag })
}

/// Whether a file may come from `url`, when `source` was asked for: over
/// `https`. A server on this very machine may use `http`, but a site may not
/// send the app there.
fn may_fetch(url: &Url, source: &Url) -> bool {
    let is_here = |url: &Url| {
        let host = url.host_str().unwrap_or_default();
        let address = host.trim_matches(['[', ']']).parse::<IpAddr>();
        url.scheme() == "http" && address.is_ok_and(|ip| ip.is_loopback())
    };
    url.scheme() == "https" || (is_here(source) && is_here(url))
}

/// What is behind these locks is whole at any time, also after a panic.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_this_machine() {
        let may = |url: &str, source: &str| {
            may_fetch(&Url::parse(url).unwrap(), &Url::parse(source).unwrap())
        };
        let site = "https://files.example/p";
        assert!(may(site, site));
        assert!(may("https://cdn.example/p", site));
        assert!(!may("http://files.example/p", site));
        assert!(!may("http://127.0.0.1/p", site));

        for here in [
            "http://127.0.0.1:80/p",
            "http://127.9.9.9/p",
            "http://[::1]:8/p",
        ] {
            assert!(may(here, here), "{here}");
            assert!(may(site, here), "{here}");
            assert!(!may("http://files.example/p", here), "{here}");
        }
        for elsewhere in [
            "http://files.example/p",
            "http://localhost/p",
            "http://127.0.0.1.example/p",
            "http://10.0.0.1/p",
            "http://0.0.0.0/p",
            "ftp://127.0.0.1/p",
            "file:///p",
        ] {
            assert!(!may(elsewhere, elsewhere), "{elsewhere}");
        }
    }
}
