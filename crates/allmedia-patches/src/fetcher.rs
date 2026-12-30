use std::{
    fmt, io,
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use allmedia_extract::PatchSet;
use allmedia_net::{
    Net, NetError, SendOptions, StatusCode, Url,
    header::{ETAG, HeaderValue, IF_NONE_MATCH},
    shown,
};
use allmedia_signed::{KeyId, MAX_LEN, PublicKey, Refusal, verify};
use tracing::{debug, info};

use crate::{
    BadPayload, Content, Error, Payload, Version,
    cache::{Cache, Held, Note},
};

/// An ETag longer than this is not worth keeping.
const MAX_ETAG: usize = 256;

/// Where a signed file comes from and who may sign it.
#[derive(Clone)]
pub struct Config {
    /// Where the signed file is. It has to be `https`; plain `http` works from
    /// a loopback address only, for tests. `None`: nothing is fetched.
    pub source: Option<Url>,
    /// Whose files are accepted. Without any, there is nothing to fetch or
    /// load, and nothing is.
    pub keys: Vec<PublicKey>,
    /// The folder of the cache. Made when there is something to put in it.
    /// Several kinds of files can share one.
    pub folder: PathBuf,
    /// The version of this app, for files that are for some versions only.
    pub app_version: Version,
    pub net: Net,
    /// How long one fetch may take, all in all.
    pub timeout: Duration,
}

impl Config {
    /// Without a source and without keys, so that nothing is fetched.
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

// By hand, because `Url` prints its query and login.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Taken apart, so that a new field can't be forgotten here.
        let Self {
            source,
            keys,
            folder,
            app_version,
            net,
            timeout,
        } = self;
        f.debug_struct("Config")
            .field("source", &source.as_ref().map(shown))
            .field("keys", keys)
            .field("folder", folder)
            .field("app_version", app_version)
            .field("net", net)
            .field("timeout", timeout)
            .finish()
    }
}

/// How a refresh went, if nothing went wrong.
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub enum Refresh<P> {
    /// No source or no key is set. No request was made.
    Off,
    /// What is in use is what is published.
    NothingNew,
    /// The server says that there is no such file (404 or 410). What is in use
    /// stays in use: to take a file back, an empty one is published.
    NotPublished,
    /// What is published is for other versions of the app. What is in use
    /// stays in use.
    NotForThisVersion { serial: u64 },
    /// What to use from now on.
    New(Arc<Published<P>>),
}

/// The payload of a file that passed every check. Only a [`Fetcher`] makes
/// one, so having it means that the file was signed as [`Content::KIND`] by a
/// key that is trusted.
#[derive(Debug, Clone, PartialEq)]
pub struct Published<P> {
    serial: u64,
    payload: P,
}

impl<P> Published<P> {
    /// The number of the file. A newer one has a higher one.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    pub fn payload(&self) -> &P {
        &self.payload
    }
}

/// The signed file in use, of one kind, and the way to a newer one. Cheap to
/// clone; clones are the same.
///
/// It does nothing by itself: the caller says when to load and to refresh.
pub struct Fetcher<P>(Arc<Inner<P>>);

/// Newer values for the constants of the site extractors.
pub type Patches = Fetcher<Payload>;

pub(crate) struct Inner<P> {
    pub(crate) config: Config,
    pub(crate) cache: Cache,
    current: Mutex<Option<Arc<Published<P>>>>,
    /// The highest serial number this process has seen, should the note on
    /// the disk get lost.
    seen: Mutex<u64>,
    /// Held for the time of a refresh, so that there is one at a time.
    turn: tokio::sync::Mutex<()>,
}

/// A genuine file, whatever it says.
struct Genuine<P> {
    bytes: Vec<u8>,
    serial: u64,
    key: KeyId,
    payload: Result<P, BadPayload>,
}

/// What there was when a refresh began.
struct Before {
    /// The highest serial number that was known.
    newest: u64,
    /// The cached file and its ETag, if a server that says "not modified"
    /// about it would settle the matter.
    cached: Option<(Vec<u8>, HeaderValue)>,
}

impl<P> Clone for Fetcher<P> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<P: Content> fmt::Debug for Fetcher<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fetcher")
            .field("kind", &P::KIND)
            .field("config", &self.0.config)
            .field("serial", &self.serial())
            .finish_non_exhaustive()
    }
}

impl Patches {
    /// The values in use. Before there are any, none, which leaves every
    /// extractor with its defaults.
    pub fn values(&self) -> Arc<PatchSet> {
        let current = self.current();
        current.map_or_else(Arc::default, |file| file.payload.patches().clone())
    }
}

impl<P: Content> Fetcher<P> {
    /// Reads nothing yet, so nothing is in use.
    pub fn new(config: Config) -> Self {
        Self(Arc::new(Inner {
            cache: Cache::new(config.folder.clone(), P::KIND),
            config,
            current: Mutex::new(None),
            seen: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        }))
    }

    /// The file in use.
    pub fn current(&self) -> Option<Arc<Published<P>>> {
        lock(&self.0.current).clone()
    }

    /// The serial number of the file in use.
    pub fn serial(&self) -> Option<u64> {
        lock(&self.0.current).as_ref().map(|file| file.serial)
    }

    /// Takes the file an earlier [`Fetcher::refresh`] left in the cache into
    /// use, for the start of the app. Makes no request.
    ///
    /// The file is checked again as if it had just arrived. `None` means that
    /// there is none for this version of the app; if there is one for others,
    /// the log says so. After an error the same is in use as before, and the
    /// next refresh puts the cache right.
    ///
    /// Reads two small files, and blocks for that long.
    pub fn load_cached(&self) -> Result<Option<Arc<Published<P>>>, Error> {
        let inner = &*self.0;
        if inner.config.keys.is_empty() {
            return Ok(None);
        }
        let Some(file) = inner.cached(&inner.cache.read_note())? else {
            return Ok(None);
        };
        let (serial, payload) = (file.serial, file.payload?);
        if !payload.is_for(inner.config.app_version) {
            info!(kind = %P::KIND, serial, "the cached file is for other versions");
            return Ok(None);
        }
        let _ = inner.take_into_use(serial, payload);
        Ok(self.current())
    }

    /// Fetches the published file and, if it is newer, puts it in the cache
    /// and takes it into use.
    ///
    /// Whatever goes wrong, what is in use stays in use and the cached file
    /// stays as it is. Without a source or a key this does nothing.
    ///
    /// If another process got a newer file while this one was waiting for its
    /// reply, that one is taken from the cache, provided that this version of
    /// the app can use it. If it can't, the reply is refused as older than one
    /// that was seen ([`Refusal::OldSerial`]), as it is from then on.
    pub async fn refresh(&self) -> Result<Refresh<P>, Error> {
        let config = &self.0.config;
        let Some(source) = config.source.clone().filter(|_| !config.keys.is_empty()) else {
            return Ok(Refresh::Off);
        };
        if !may_fetch(&source, &source) {
            return Err(Error::Insecure(shown(&source)));
        }
        let _turn = self.0.turn.lock().await;

        let from = shown(&source);
        let before = self.on_disk(move |inner| inner.before(&from)).await?;
        let etag = before.cached.as_ref().map(|(_, etag)| etag);
        let reply = tokio::time::timeout(config.timeout, fetch(&config.net, &source, etag))
            .await
            .map_err(|_| Error::TimedOut(config.timeout))??;
        let (bytes, etag) = match (reply, before.cached) {
            (Reply::File { bytes, etag }, _) => (bytes, etag),
            (Reply::NotModified, Some((bytes, etag))) => (bytes, Some(etag)),
            // `fetch` tells this only if it was given an ETag.
            (Reply::NotModified, None) => return Ok(Refresh::NothingNew),
            (Reply::NotThere, _) => return Ok(Refresh::NotPublished),
        };
        self.on_disk(move |inner| inner.arrived(bytes, shown(&source), etag, before.newest))
            .await?
    }

    /// Runs `work`, which reads and writes files, where that holds up nothing
    /// else.
    pub(crate) async fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Inner<P>) -> T + Send + 'static,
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

impl<P: Content> Inner<P> {
    /// Checks the signature, the kind and the serial number of a file.
    fn check(&self, bytes: Vec<u8>, min_serial: u64) -> Result<Genuine<P>, Error> {
        let file = verify(&bytes, P::KIND, &self.config.keys, min_serial)?;
        let (serial, key) = (file.serial(), file.key());
        let payload = P::parse(file.payload());
        Ok(Genuine {
            bytes,
            serial,
            key,
            payload,
        })
    }

    /// The file in the cache. One that is older than the note says, or than
    /// the one in use, was put there by somebody else and is refused.
    fn cached(&self, note: &Note) -> Result<Option<Genuine<P>>, Error> {
        let Some(bytes) = self.cache.read_signed()? else {
            return Ok(None);
        };
        let noted = note.held.as_ref().map_or(0, |held| held.serial);
        self.check(bytes, noted.max(self.in_use())).map(Some)
    }

    fn in_use(&self) -> u64 {
        let current = lock(&self.current);
        current.as_ref().map_or(0, |file| file.serial)
    }

    /// The highest serial number that is known.
    fn newest(&self, note: &Note, cached: Option<&Genuine<P>>) -> u64 {
        [
            note.newest(&self.config.keys),
            cached.map_or(0, |file| file.serial),
            self.in_use(),
            *lock(&self.seen),
        ]
        .into_iter()
        .fold(0, u64::max)
    }

    fn before(&self, source: &str) -> Before {
        let note = self.cache.read_note();
        let file = self.cached(&note).ok().flatten();
        let newest = self.newest(&note, file.as_ref());
        let cached = || {
            let (file, held) = (file?, note.held?);
            let same = held.serial == file.serial && held.source == source;
            // It may have been fetched by another version of the app.
            let usable = same
                && file
                    .payload
                    .is_ok_and(|p| p.is_for(self.config.app_version));
            let etag = HeaderValue::try_from(held.etag?).ok()?;
            usable.then_some((file.bytes, etag))
        };
        Before {
            newest,
            cached: cached(),
        }
    }

    /// Deals with a file that came from `source`. `newest_before` is the
    /// highest number that was known when it was asked for.
    fn arrived(
        &self,
        bytes: Vec<u8>,
        source: String,
        etag: Option<HeaderValue>,
        newest_before: u64,
    ) -> Result<Refresh<P>, Error> {
        // Its number is looked at below. What is not genuine leaves no trace.
        let file = self.check(bytes, 0)?;
        let serial = file.serial;
        let app = self.config.app_version;

        // Until all is written: another process may have a newer one.
        let _hold = self.cache.hold()?;
        let mut note = self.cache.read_note();
        let cached = self.cached(&note).ok().flatten();
        let newest = self.newest(&note, cached.as_ref());
        if serial < newest {
            // It was not old when it was asked for: another process has
            // brought a newer one since.
            if serial >= newest_before
                && let Some(cached) = cached
                && cached.serial > serial
                && let Ok(payload) = cached.payload
                && payload.is_for(app)
            {
                debug!(kind = %P::KIND, serial, newer = cached.serial, "overtaken");
                return Ok(self.take_into_use(cached.serial, payload));
            }
            return Err(Refusal::OldSerial {
                serial,
                min: newest,
            }
            .into());
        }

        // It is genuine, so its number counts, whatever the rest of it says.
        *lock(&self.seen) = serial;
        let old_note = note.clone();
        note.saw(file.key, serial);
        let write_note = |note: &Note| match *note == old_note {
            true => Ok(()),
            false => self.cache.write_note(note),
        };
        let payload = match file.payload {
            Ok(payload) if payload.is_for(app) => payload,
            other => {
                write_note(&note)?;
                other?;
                debug!(kind = %P::KIND, serial, "the published file is for other versions");
                return Ok(Refresh::NotForThisVersion { serial });
            }
        };
        // The file before the note about it: should there be no time for the
        // note, a file that is newer than it says is fine, but not an older
        // one.
        if cached.is_none_or(|cached| cached.bytes != file.bytes)
            && let Err(e) = self.cache.write_signed(&file.bytes)
        {
            // There may be room for the number at least.
            let _ = write_note(&note);
            return Err(e);
        }
        note.held = Some(Held {
            serial,
            source,
            etag: etag
                .and_then(|etag| etag.to_str().ok().map(str::to_owned))
                .filter(|etag| etag.len() <= MAX_ETAG),
        });
        write_note(&note)?;
        Ok(self.take_into_use(serial, payload))
    }

    /// Tells whether that changed anything.
    fn take_into_use(&self, serial: u64, payload: P) -> Refresh<P> {
        let new = Published { serial, payload };
        let mut current = lock(&self.current);
        // Something newer may have come while this was read from the cache.
        let stays = |current: &Published<P>| current.serial > serial || *current == new;
        if current.as_deref().is_some_and(stays) {
            return Refresh::NothingNew;
        }
        debug!(kind = %P::KIND, serial, "a signed file is taken into use");
        let new = Arc::new(new);
        *current = Some(new.clone());
        Refresh::New(new)
    }
}

enum Reply {
    File {
        bytes: Vec<u8>,
        etag: Option<HeaderValue>,
    },
    /// Only for a request with an ETag.
    NotModified,
    NotThere,
}

async fn fetch(net: &Net, source: &Url, known: Option<&HeaderValue>) -> Result<Reply, Error> {
    let mut request = net.get(source.clone());
    if let Some(etag) = known {
        request = request.header(IF_NONE_MATCH, etag);
    }
    let mut options = SendOptions::new();
    if source.scheme() == "https" {
        // Every step of a redirect, not only the last one.
        options = options.https_only();
    }
    let request = request.build().map_err(NetError::from)?;
    let mut reply = match net.send_any_with(request, &options).await {
        Err(NetError::NotHttps { url }) => return Err(Error::Insecure(shown(&url))),
        reply => reply?,
    };
    if !may_fetch(reply.url(), source) {
        return Err(Error::Insecure(shown(reply.url())));
    }
    if known.is_some() && reply.status() == StatusCode::NOT_MODIFIED {
        return Ok(Reply::NotModified);
    }
    if [StatusCode::NOT_FOUND, StatusCode::GONE].contains(&reply.status()) {
        return Ok(Reply::NotThere);
    }
    if let Some(refused) = reply.status_error() {
        return Err(match reply.retry_after() {
            Some(after) => Error::NotNow { after, refused },
            None => refused.into(),
        });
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
