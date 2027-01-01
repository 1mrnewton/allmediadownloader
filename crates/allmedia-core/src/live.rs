//! Repairs for site extractors that come without a release of the app: signed
//! files with newer values for their constants (`allmedia-patches`) and with
//! extractors as scripts (`allmedia-scripts`).
//!
//! [`Sites`] is what pages are read with. It holds the extractors and their
//! values as one thing, so that both change together, and whoever has begun to
//! read a page goes on with what it began with. `look` fetches the files: it
//! is a task of its own, and nothing but a page that isn't understood ever
//! waits for it.

mod look;

use std::{
    fmt,
    path::{Path, PathBuf},
    pin::pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use allmedia_engine::SourceRequest;
use allmedia_extract::{ExtractCx, ExtractError, Extraction, Registry};
use allmedia_net::{Limiting, NetConfig, NetError, Url, shown};
pub use allmedia_scripts::PublicKey;
use tokio::{sync::watch, time::sleep};
use tracing::info;

use look::Fixes;

/// Where repairs for site extractors come from and who may sign them
/// ([`crate::CoreConfig::live_fixes`]).
///
/// What an earlier run left in the folder is used from the start, without the
/// network. The published files are fetched every few hours, and sooner when a
/// site has changed. When that was last done is kept in the folder, for the
/// next start and for the other programs that share it. Nothing waits for a
/// look: not the start, not a download, not the shutdown. Whatever goes wrong
/// with a file, the extractors go on with what they have, at worst with what
/// is built in, and the log says why.
#[derive(Clone)]
pub struct LiveFixes {
    /// Whose files are accepted. One key as a rule, and two for as long as one
    /// takes the place of the other. Without any, nothing is fetched and
    /// nothing is read from the folder.
    pub keys: Vec<PublicKey>,
    pub sources: LiveSources,
    /// The folder of the cache. Made when there is something to put in it.
    /// Several programs can share one, also at the same moment.
    pub folder: PathBuf,
    /// How long after a look at a source comes the next one, whichever program
    /// makes it. Up to a sixth is added to that, so that not everybody asks at
    /// the same moment. After a look that failed the pause is shorter, unless
    /// the server says how long it wants to be left alone.
    pub look_every: Duration,
    /// A page that an extractor doesn't understand is a reason to look at
    /// once, and to try that link once more if there is something new. This is
    /// how old the last look has to be for that. A server that wants to be left
    /// alone is not asked for it.
    pub look_again_after: Duration,
}

/// The addresses of the signed files. They have to be `https`; plain `http`
/// works from a loopback address only, for tests. `None`: that kind of file is
/// not fetched.
#[derive(Clone, Default)]
pub struct LiveSources {
    /// Newer values for the constants of the extractors.
    pub patches: Option<Url>,
    /// Extractors as scripts.
    pub scripts: Option<Url>,
}

/// The key and the addresses that are built into the app.
#[cfg_attr(feature = "stand-in", allow(dead_code, reason = "not for a test"))]
struct BuiltIn {
    /// Public halves, as `allmedia-sign public` prints them.
    keys: &'static [&'static str],
    /// `None` for a file that is never published.
    patches: Option<&'static str>,
    scripts: Option<&'static str>,
}

/// **The one place for the key and the addresses of the published files.**
///
/// There are none yet, so nothing is fetched. How to make the key and what to
/// publish is in `apps/allmedia-sign/README.md`. It goes here as
///
/// ```text
/// Some(BuiltIn {
///     keys: &["<the 64 digits of the public half of allmedia-patches.key>"],
///     patches: Some("https://<address>/patches.signed"),
///     scripts: Some("https://<address>/scripts.signed"),
/// })
/// ```
///
/// Nothing else is to be done. The apps have it switched on already, and an
/// address where there is no file yet does no harm.
#[cfg_attr(feature = "stand-in", allow(dead_code, reason = "not for a test"))]
const BUILT_IN: Option<BuiltIn> = None;

/// What takes the place of [`BUILT_IN`] in the tests of the apps. They start
/// the real programs hundreds of times, and must not ask the real address.
#[cfg(feature = "stand-in")]
mod stand_in {
    use std::cell::RefCell;

    use super::{LiveFixes, LiveSources, PublicKey};

    thread_local! {
        static STAND_IN: RefCell<Option<(Vec<PublicKey>, LiveSources)>> =
            const { RefCell::new(None) };
    }

    pub(super) fn get() -> Option<(Vec<PublicKey>, LiveSources)> {
        STAND_IN.with_borrow(Clone::clone)
    }

    impl LiveFixes {
        /// For tests: as long as `run` runs, and on this thread only,
        /// [`LiveFixes::built_in`] finds this key and these addresses. Without
        /// them it finds nothing, whatever is built in.
        pub fn with_stand_in<T>(
            keys: Vec<PublicKey>,
            sources: LiveSources,
            run: impl FnOnce() -> T,
        ) -> T {
            STAND_IN.set(Some((keys, sources)));
            let result = run();
            STAND_IN.set(None);
            result
        }
    }
}

impl LiveFixes {
    /// Looks every six hours, and at a page that isn't understood if the last
    /// look is five minutes old.
    pub fn new(keys: Vec<PublicKey>, sources: LiveSources, folder: impl Into<PathBuf>) -> Self {
        Self {
            keys,
            sources,
            folder: folder.into(),
            look_every: Duration::from_secs(6 * 60 * 60),
            look_again_after: Duration::from_secs(5 * 60),
        }
    }

    /// What is built into the app, with the cache in `data`, its data folder.
    /// `None` until the project has a key and an address.
    pub fn built_in(data: &Path) -> Option<Self> {
        #[cfg(not(feature = "stand-in"))]
        let built_in = BUILT_IN.and_then(|built_in| built_in.read());
        #[cfg(feature = "stand-in")]
        let built_in = stand_in::get();
        let (keys, sources) = built_in?;
        Some(Self::new(keys, sources, data.join("live-fixes")))
    }
}

#[cfg_attr(feature = "stand-in", allow(dead_code, reason = "not for a test"))]
impl BuiltIn {
    /// `None` if one of the texts can't be read. A test sees to that.
    fn read(&self) -> Option<(Vec<PublicKey>, LiveSources)> {
        let keys = self.keys.iter().map(|key| key.parse().ok());
        let source = |link: Option<&str>| link.map(str::parse).transpose().ok();
        let sources = LiveSources {
            patches: source(self.patches)?,
            scripts: source(self.scripts)?,
        };
        Some((keys.collect::<Option<_>>()?, sources))
    }
}

// Both by hand, because `Url` prints its query and login.
impl fmt::Debug for LiveFixes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Taken apart, so that a new field can't be forgotten here.
        let Self {
            keys,
            sources,
            folder,
            look_every,
            look_again_after,
        } = self;
        f.debug_struct("LiveFixes")
            .field("keys", keys)
            .field("sources", sources)
            .field("folder", folder)
            .field("look_every", look_every)
            .field("look_again_after", look_again_after)
            .finish()
    }
}

impl fmt::Debug for LiveSources {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { patches, scripts } = self;
        f.debug_struct("LiveSources")
            .field("patches", &patches.as_ref().map(shown))
            .field("scripts", &scripts.as_ref().map(shown))
            .finish()
    }
}

/// Which repairs for site extractors are in use
/// ([`crate::CoreHandle::live_fixes`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LiveStatus {
    /// The number of the file with newer values. `None`: those that are built
    /// in count.
    pub patches: Option<u64>,
    /// The number of the file with scripts. `None`: the extractors that are
    /// built in do all the work.
    pub scripts: Option<u64>,
    /// When the sources were last asked for newer files, in Unix
    /// milliseconds, whatever came of it. This core or an earlier one did, or
    /// another program with the same folder. If there are two sources, the time
    /// of the one that was asked longer ago; `None` until both were.
    pub looked_at: Option<i64>,
    /// That look failed, for at least one of the files: the source could not
    /// be reached, or what it has was refused. The log says why. That a file
    /// is not published is no failure.
    pub look_failed: bool,
}

/// What pages are read with. Cheap to clone; clones are the same.
#[derive(Clone)]
pub(crate) struct Sites(Arc<Shared>);

struct Shared {
    /// What counts from now on. Whoever waits for something new watches it.
    current: watch::Sender<Arc<Reader>>,
    fixes: Option<Fixes>,
}

/// The extractors and their values. Never changed, only replaced as a whole.
struct Reader {
    /// With the values in it.
    cx: ExtractCx,
    /// With the scripts in front.
    registry: Registry,
    /// The numbers of the files both are from.
    patches: Option<u64>,
    scripts: Option<u64>,
}

impl Reader {
    async fn extract(&self, link: &SourceRequest) -> Result<Extraction, ExtractError> {
        self.registry.extract(&self.cx(link), &link.url).await
    }

    fn cx(&self, link: &SourceRequest) -> ExtractCx {
        (self.cx)
            .with_link_headers(&link.url, &link.headers)
            .with_hop_headers(link.each_hop.clone())
    }
}

impl Sites {
    /// The extractors as they are, for good.
    #[cfg(test)]
    pub(crate) fn fixed(cx: ExtractCx, registry: Registry) -> Self {
        Self::with(cx, registry, None)
    }

    /// `registry` are the built-in extractors. With `live`, what is in the
    /// cache is in use when this returns; [`Sites::keep_fresh`] does the rest.
    pub(crate) fn load(
        cx: ExtractCx,
        registry: Registry,
        live: Option<&LiveFixes>,
        net: &NetConfig,
    ) -> Result<Self, NetError> {
        let fixes = live.map(|live| Fixes::new(live, &cx, &registry, net));
        let sites = Self::with(cx, registry, fixes.transpose()?);
        if let Some(fixes) = &sites.0.fixes {
            fixes.load_cached();
            sites.0.take_over(fixes);
        }
        Ok(sites)
    }

    fn with(cx: ExtractCx, registry: Registry, fixes: Option<Fixes>) -> Self {
        let reader = Reader {
            cx,
            registry,
            patches: None,
            scripts: None,
        };
        Self(Arc::new(Shared {
            current: watch::Sender::new(Arc::new(reader)),
            fixes,
        }))
    }

    /// Looks for newer files in a task of its own, now and then until
    /// `closing` is raised. To be called once.
    pub(crate) fn keep_fresh(&self, closing: watch::Receiver<bool>) {
        look::keep_fresh(&self.0, closing);
    }

    /// What is behind `link`, asked with the headers that came with it. If the
    /// site seems to have changed, newer files are looked for, and with
    /// something new the link is tried once more: with each of the two files,
    /// as one can come long before the other.
    pub(crate) async fn extract(&self, link: &SourceRequest) -> Result<Extraction, ExtractError> {
        let mut current = self.0.current.subscribe();
        let mut used = current.borrow_and_update().clone();
        let mut result = used.extract(link).await;
        let Some(fixes) = &self.0.fixes else {
            return result;
        };
        let mut patience = pin!(sleep(fixes.patience));
        let mut look = None;
        while result.as_ref().is_err_and(has_changed) {
            let now = current.borrow_and_update().clone();
            if !Arc::ptr_eq(&used, &now) {
                info!(url = shown(&link.url), "trying the page again, repaired");
                result = now.extract(link).await;
                used = now;
                continue;
            }
            let look = look.get_or_insert_with(|| fixes.look_now());
            tokio::select! {
                // What a look has brought is in use before it is over.
                biased;
                _ = current.changed() => {}
                _ = look.recv() => return result,
                () = &mut patience => return result,
            }
        }
        result
    }

    /// For another request to `link`, with the headers that came with it.
    pub(crate) fn cx(&self, link: &SourceRequest) -> ExtractCx {
        self.0.current().cx(link)
    }

    /// The id of the site extractor for `url`, if there is one.
    pub(crate) fn site_of(&self, url: &Url) -> Option<&'static str> {
        self.0.current().registry.site_for(url).map(|e| e.id())
    }

    /// Whether the site extractor for `url` is sure to find nothing there.
    /// `None` if there is no such extractor.
    pub(crate) fn refuses(&self, url: &Url) -> Option<bool> {
        let current = self.0.current();
        current.registry.site_for(url).map(|site| site.refuses(url))
    }

    /// See [`crate::CoreHandle::limited`]. Pages are read with the client that
    /// downloads, whose word this is.
    pub(crate) fn limited(&self) -> Option<Limiting> {
        self.0.current().cx.net().limited()
    }

    pub(crate) fn status(&self) -> LiveStatus {
        let current = self.0.current();
        let last = self.0.fixes.as_ref().and_then(Fixes::last_look);
        LiveStatus {
            patches: current.patches,
            scripts: current.scripts,
            looked_at: last.map(|last| unix_ms(last.at)),
            look_failed: last.is_some_and(|last| last.failed),
        }
    }
}

impl Shared {
    fn current(&self) -> Arc<Reader> {
        self.current.borrow().clone()
    }

    /// What `fixes` has by now is used by everybody who begins from here on.
    /// Never called twice at the same time.
    fn take_over(&self, fixes: &Fixes) {
        self.current.send_replace(Arc::new(fixes.reader()));
    }
}

impl fmt::Debug for Sites {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let current = self.0.current();
        f.debug_struct("Sites")
            .field("registry", &current.registry)
            .field("patches", &current.patches)
            .field("scripts", &current.scripts)
            .finish_non_exhaustive()
    }
}

/// Whether the user would read that the site may have changed
/// ([`crate::FailureFacts::page_not_understood`]).
fn has_changed(error: &ExtractError) -> bool {
    matches!(
        error.reason(),
        ExtractError::Parse { .. } | ExtractError::RedirectLoop(_)
    )
}

pub(crate) fn unix_ms(at: SystemTime) -> i64 {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

/// What is behind these locks is whole at any time, also after a panic.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Failure;

    #[test]
    fn a_page_is_tried_again_where_the_user_would_read_that_the_site_changed() {
        let url = || Url::parse("https://site.example/1").unwrap();
        let errors = [
            ExtractError::Unsupported(url()),
            ExtractError::NoMedia(url()),
            ExtractError::PlainFile(url()),
            ExtractError::parse("site", "no player"),
            ExtractError::NotSupported("photo posts"),
            ExtractError::LoginRequired,
            ExtractError::NotFound,
            ExtractError::GeoBlocked,
            ExtractError::Drm,
            ExtractError::RateLimited,
            ExtractError::Refused("too many downloads".into()),
            ExtractError::RedirectLoop(url()),
            ExtractError::Net(NetError::NotHttps { url: url() }),
        ];
        let mut changed = 0;
        for error in errors {
            let ours = has_changed(&error);
            changed += usize::from(ours);
            let words = error.to_string();
            let told = Failure::from(error).facts.page_not_understood;
            assert_eq!(ours, told, "{words}");
        }
        assert_eq!(changed, 2);
    }

    /// The public key of the first test in RFC 8032: nobody's.
    const EXAMPLE: BuiltIn = BuiltIn {
        keys: &["d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"],
        patches: Some("https://files.example/patches.signed"),
        scripts: Some("https://files.example/scripts.signed"),
    };

    /// Fails for a slip in the texts, with which the apps would quietly fetch
    /// nothing.
    #[test]
    fn what_is_built_in_can_be_used() {
        let Some(built_in) = &BUILT_IN else {
            return;
        };
        let (keys, sources) = built_in.read().expect("every text can be read");
        assert!(!keys.is_empty(), "nothing is fetched without a key");
        let sources = [sources.patches, sources.scripts];
        let sources: Vec<Url> = sources.into_iter().flatten().collect();
        assert!(!sources.is_empty(), "there is nowhere to look");
        assert!(sources.iter().all(|source| source.scheme() == "https"));
        let example: PublicKey = EXAMPLE.keys[0].parse().unwrap();
        assert!(!keys.contains(&example), "its secret half is public");
    }

    #[test]
    fn a_built_in_key_and_its_addresses_arrive() {
        let (keys, sources) = EXAMPLE.read().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].to_string(), EXAMPLE.keys[0]);
        let link = |source: &Option<Url>| source.as_ref().map(Url::to_string);
        assert_eq!(link(&sources.patches).as_deref(), EXAMPLE.patches);
        assert_eq!(link(&sources.scripts).as_deref(), EXAMPLE.scripts);

        // Only one kind of file is published.
        let scripts = None;
        let (_, sources) = BuiltIn { scripts, ..EXAMPLE }.read().unwrap();
        assert!(sources.patches.is_some() && sources.scripts.is_none());

        for keys in [&["d75a"], &["not hexadecimal"]] {
            assert!(BuiltIn { keys, ..EXAMPLE }.read().is_none());
        }
        let patches = Some("no address");
        assert!(BuiltIn { patches, ..EXAMPLE }.read().is_none());
    }

    #[test]
    fn debug_output_shows_no_secrets() {
        let source = Url::parse("https://me:hunter2@files.example/p?token=hunter2").unwrap();
        let sources = LiveSources {
            patches: Some(source.clone()),
            scripts: Some(source),
        };
        let told = format!("{:?}", LiveFixes::new(Vec::new(), sources, "/data"));
        assert!(told.contains("files.example"), "{told}");
        assert!(!told.contains("hunter2"), "{told}");
    }
}
