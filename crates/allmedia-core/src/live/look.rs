//! Looking for newer signed files: at the start, every few hours after that,
//! and when a page isn't understood.
//!
//! Each of the two files has looks of its own, with their own pauses: they may
//! be on different servers, and one that is slow or missing is no reason to
//! keep the other from being used. One task does all of it ([`keep_fresh`]).
//! So there is one look at a time for each file, and nobody who stops waiting
//! for a look stops the look.

use std::{
    convert::Infallible,
    hash::{BuildHasher, RandomState},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use allmedia_extract::{ExtractCx, Registry};
use allmedia_net::{Net, NetConfig, NetError, RetryPolicy};
use allmedia_patches::{
    Config, Content, Error, Fetcher, Patches, Payload, Published, Refresh, Version,
};
use allmedia_scripts::{Limits, Payload as ScriptsPayload, Scripts, with_scripts};
use tokio::{
    sync::{mpsc, watch},
    time::sleep,
};
use tracing::{debug, info, warn};

use super::{LiveFixes, Reader, Shared, lock};
use crate::source::raised;

/// The pause after the first look that fails. It doubles with each one after
/// that, up to [`LiveFixes::look_every`].
const FIRST_PAUSE: Duration = Duration::from_secs(5 * 60);

/// No pause is longer, whatever a server or the app's own setting says.
const LONGEST_PAUSE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How long a page that isn't understood waits for something new. It has
/// failed already; a server that says nothing should not keep that from the
/// user.
const PATIENCE: Duration = Duration::from_secs(10);

/// The longest single sleep. The clock on the wall goes on while the computer
/// sleeps, but timers don't, so it is looked at now and then.
const GLANCE: Duration = Duration::from_secs(10 * 60);

/// Somebody waits for a look. Nothing is ever sent: the end of the look drops
/// it, and that is the answer.
type Ask = mpsc::Sender<Infallible>;

/// The signed files, and what they repair.
pub(super) struct Fixes {
    patches: File<Payload>,
    scripts: File<ScriptsPayload>,
    app: Version,
    /// The built-in extractors. A file of scripts replaces the one before it,
    /// so it is always put in front of these.
    base: Registry,
    /// Without any values.
    cx: ExtractCx,
    pace: Pace,
    pub(super) patience: Duration,
}

/// How often to look.
struct Pace {
    /// [`LiveFixes::look_every`]
    every: Duration,
    /// [`LiveFixes::look_again_after`]
    again_after: Duration,
}

/// One of the signed files, and the looks for a newer one.
struct File<P> {
    fetcher: Fetcher<P>,
    /// Whether there is a source and a key.
    can_look: bool,
    ask: mpsc::UnboundedSender<Ask>,
    /// Until [`keep_fresh`] takes it. Gone from the start if there is nowhere
    /// to look.
    asked: Mutex<Option<mpsc::UnboundedReceiver<Ask>>>,
    /// `None` until the first look is over.
    last_look: Mutex<Option<LastLook>>,
}

#[derive(Clone, Copy)]
pub(super) struct LastLook {
    pub(super) at: SystemTime,
    pub(super) failed: bool,
}

/// How a look went.
#[derive(Debug, Default, PartialEq)]
struct Outcome {
    is_new: bool,
    failed: bool,
    /// What the server wants to be left alone for.
    leave_alone: Option<Duration>,
}

impl Fixes {
    /// Reads nothing yet.
    pub(super) fn new(
        live: &LiveFixes,
        cx: &ExtractCx,
        base: &Registry,
        net: &NetConfig,
    ) -> Result<Self, NetError> {
        // A client of its own: it never takes a connection a download could
        // have, and it doesn't try again by itself.
        let net = Net::new(&NetConfig {
            retry: RetryPolicy::NONE,
            ..net.clone()
        })?;
        // All crates of the app have one version.
        let app = env!("CARGO_PKG_VERSION");
        let app: Version = app.parse().expect("a version of three numbers");
        let config = |source: &Option<_>| {
            let mut config = Config::new(net.clone(), &live.folder, app);
            config.source.clone_from(source);
            config.keys.clone_from(&live.keys);
            config
        };
        Ok(Self {
            patches: File::new(config(&live.sources.patches)),
            scripts: File::new(config(&live.sources.scripts)),
            app,
            base: base.clone(),
            cx: cx.clone(),
            pace: Pace {
                every: live.look_every,
                again_after: live.look_again_after,
            },
            patience: PATIENCE,
        })
    }

    /// Takes into use what an earlier run left. Makes no request.
    pub(super) fn load_cached(&self) {
        cached(self.patches.fetcher.load_cached());
        cached(self.scripts.fetcher.load_cached());
    }

    /// What to read pages with, by the files in use.
    pub(super) fn reader(&self) -> Reader {
        let patches: &Patches = &self.patches.fetcher;
        let scripts = self.scripts.fetcher.current();
        let registry = match &scripts {
            Some(file) => {
                let scripts = Scripts::from(&**file);
                with_scripts(&scripts, self.app, &self.base, Limits::default())
            }
            None => self.base.clone(),
        };
        Reader {
            cx: self.cx.clone().with_patches(patches.values()),
            registry,
            patches: patches.serial(),
            scripts: scripts.map(|file| file.serial()),
        }
    }

    /// Asks for a look at each of the files. What is returned ends when both
    /// are over. If the last look was a moment ago, or the server wants to be
    /// left alone, that is at once.
    pub(super) fn look_now(&self) -> mpsc::Receiver<Infallible> {
        let (ask, answer) = mpsc::channel(1);
        // An error means that nobody looks there, and drops it.
        let _ = self.patches.ask.send(ask.clone());
        let _ = self.scripts.ask.send(ask);
        answer
    }

    /// `None` until each of the files there is a source for was looked for.
    /// The time is that of the look that is longer ago.
    pub(super) fn last_look(&self) -> Option<LastLook> {
        let (patches, scripts) = (&self.patches, &self.scripts);
        let looks = [
            patches.can_look.then(|| *lock(&patches.last_look)),
            scripts.can_look.then(|| *lock(&scripts.last_look)),
        ];
        let looks: Option<Vec<LastLook>> = looks.into_iter().flatten().collect();
        let looks = looks?;
        Some(LastLook {
            at: looks.iter().map(|look| look.at).min()?,
            failed: looks.iter().any(|look| look.failed),
        })
    }
}

/// Looks for newer files until `closing` is raised, in a task of its own.
pub(super) fn keep_fresh(shared: &Arc<Shared>, mut closing: watch::Receiver<bool>) {
    if shared.fixes.is_none() {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        let Some(fixes) = &shared.fixes else {
            return;
        };
        // What is left half done by the end of a look is as if it had not
        // begun.
        tokio::select! {
            () = raised(&mut closing) => {}
            // In one task, so that each takes over with what the other has.
            _ = async {
                tokio::join!(
                    fixes.patches.look_again_and_again(&shared, fixes),
                    fixes.scripts.look_again_and_again(&shared, fixes),
                )
            } => {}
        }
    });
}

impl<P: Counted> File<P> {
    fn new(config: Config) -> Self {
        let can_look = config.source.is_some() && !config.keys.is_empty();
        let (ask, asked) = mpsc::unbounded_channel();
        Self {
            fetcher: Fetcher::new(config),
            can_look,
            ask,
            asked: Mutex::new(can_look.then_some(asked)),
            last_look: Mutex::default(),
        }
    }

    async fn look_again_and_again(&self, shared: &Shared, fixes: &Fixes) {
        let Some(mut asked) = lock(&self.asked).take() else {
            return;
        };
        let mut failures = 0;
        let mut ask = None;
        loop {
            let look = judge(self.fetcher.refresh().await);
            if look.is_new {
                // Whatever becomes of the other file.
                shared.take_over(fixes);
            }
            failures = if look.failed { failures + 1 } else { 0 };
            let now = SystemTime::now();
            *lock(&self.last_look) = Some(LastLook {
                at: now,
                failed: look.failed,
            });
            // This look is for everybody who has asked by now.
            drop(ask);
            while asked.try_recv().is_ok() {}

            let pause = pause(failures, look.leave_alone, fixes.pace.every, luck());
            debug!(kind = %P::KIND, failures, ?pause, "the next look for a newer signed file");
            let leave_alone = look.leave_alone.unwrap_or_default();
            let not_before = now + fixes.pace.again_after.max(leave_alone).min(LONGEST_PAUSE);
            ask = until(now + pause, not_before, &mut asked).await;
        }
    }
}

/// Waits for the time `due`, or for somebody who asks at `not_before` or
/// later. Who asks sooner has an answer at once.
async fn until(
    due: SystemTime,
    not_before: SystemTime,
    asked: &mut mpsc::UnboundedReceiver<Ask>,
) -> Option<Ask> {
    while let Ok(left) = due.duration_since(SystemTime::now())
        && !left.is_zero()
    {
        tokio::select! {
            () = sleep(left.min(GLANCE)) => {}
            ask = asked.recv() => {
                if SystemTime::now() >= not_before {
                    return ask;
                }
            }
        }
    }
    None
}

/// How long to wait after a look. `failures` are those in a row up to this
/// one. `luck`, from 0 to 1, spreads the apps out: up to a sixth is added.
fn pause(failures: u32, leave_alone: Option<Duration>, every: Duration, luck: f64) -> Duration {
    let every = every.min(LONGEST_PAUSE);
    let pause = match failures.checked_sub(1) {
        None => every,
        Some(before) => FIRST_PAUSE
            .saturating_mul(2_u32.saturating_pow(before))
            .min(every),
    };
    let pause = pause.max(leave_alone.unwrap_or_default().min(LONGEST_PAUSE));
    pause + pause.mul_f64(luck.clamp(0.0, 1.0) / 6.0)
}

/// A number from 0 to 1. Each `RandomState` has another seed.
fn luck() -> f64 {
    RandomState::new().hash_one(()) as f64 / u64::MAX as f64
}

/// How many repairs a file has: values, or scripts.
trait Counted: Content {
    fn count(&self) -> usize;
}

impl Counted for Payload {
    fn count(&self) -> usize {
        self.len()
    }
}

impl Counted for ScriptsPayload {
    fn count(&self) -> usize {
        self.ids().count()
    }
}

fn accepted<P: Counted>(file: &Published<P>, from: &'static str) {
    let (number, count) = (file.serial(), file.payload().count());
    info!(kind = %P::KIND, number, count, from, "a signed file is in use");
}

/// Tells the log what came of the cache.
fn cached<P: Counted>(result: Result<Option<Arc<Published<P>>>, Error>) {
    match result {
        Ok(Some(file)) => accepted(&file, "cache"),
        Ok(None) => {}
        Err(e) => warn!(kind = %P::KIND, "the signed file in the cache can't be used: {e}"),
    }
}

/// Tells the log what came of a look. The errors have no query of a link in
/// them.
fn judge<P: Counted>(result: Result<Refresh<P>, Error>) -> Outcome {
    let kind = P::KIND;
    match result {
        Ok(Refresh::New(file)) => {
            accepted(&file, "source");
            Outcome {
                is_new: true,
                ..Outcome::default()
            }
        }
        Ok(Refresh::NotForThisVersion { serial }) => {
            let why = "it is for other versions of the app";
            info!(%kind, number = serial, "a signed file can't be used: {why}");
            Outcome::default()
        }
        // Nothing has gone wrong: of the two files there may be only one.
        Ok(Refresh::NotPublished) => {
            info!(%kind, "no signed file is published");
            Outcome::default()
        }
        Ok(Refresh::NothingNew | Refresh::Off) => Outcome::default(),
        Err(e) => {
            let leave_alone = match &e {
                Error::NotNow { after, .. } => Some(*after),
                _ => None,
            };
            match &e {
                // Being offline is nothing to warn of.
                Error::Net(_) | Error::NotNow { .. } | Error::TimedOut(_) => {
                    info!(%kind, "couldn't look for a newer signed file: {e}");
                }
                _ => warn!(%kind, "a signed file can't be used: {e}"),
            }
            Outcome {
                failed: true,
                leave_alone,
                ..Outcome::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use allmedia_engine::SourceRequest;
    use allmedia_extract::{BoxFuture, ExtractError, Extraction, Extractor, Url};
    use allmedia_signed::SigningKey;
    use allmedia_testkit::{Server, ServerConfig, serve};

    use super::*;
    use crate::live::{LiveSources, Sites};

    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(60 * 60);
    const FILE: &str = "/patches.signed";

    #[test]
    fn pauses_grow_with_the_failures() {
        let pause = |failures| pause(failures, None, 6 * HOUR, 0.0);
        assert_eq!(pause(0), 6 * HOUR);
        let minutes = [5, 10, 20, 40, 80, 160, 320, 360, 360];
        for (failures, minutes) in (1..).zip(minutes) {
            assert_eq!(pause(failures), minutes * MINUTE, "{failures}");
        }
        assert_eq!(pause(u32::MAX), 6 * HOUR);
    }

    #[test]
    fn a_pause_is_as_long_as_the_server_wants_but_no_longer_than_a_week() {
        let wanted = |after| pause(1, Some(after), 6 * HOUR, 0.0);
        assert_eq!(wanted(MINUTE), 5 * MINUTE);
        assert_eq!(wanted(9 * HOUR), 9 * HOUR);
        assert_eq!(wanted(Duration::MAX), LONGEST_PAUSE);
        assert_eq!(pause(0, None, Duration::MAX, 0.0), LONGEST_PAUSE);
    }

    #[test]
    fn luck_adds_up_to_a_sixth() {
        assert_eq!(pause(0, None, 6 * HOUR, 0.5), 6 * HOUR + 30 * MINUTE);
        assert_eq!(pause(0, None, 6 * HOUR, 1.0), 7 * HOUR);
        assert_eq!(pause(1, Some(HOUR), 6 * HOUR, 1.0), HOUR + 10 * MINUTE);
        let luck: Vec<f64> = (0..50).map(|_| luck()).collect();
        assert!(luck.iter().all(|luck| (0.0..=1.0).contains(luck)));
        assert!(luck.iter().any(|other| *other != luck[0]), "{luck:?}");
    }

    #[tokio::test]
    async fn who_asks_too_soon_is_answered_and_who_asks_later_makes_it_look() {
        let (tx, mut asked) = mpsc::unbounded_channel();
        let ask = || {
            let (ask, answer) = mpsc::channel(1);
            tx.send(ask).unwrap();
            answer
        };
        let later = SystemTime::now() + HOUR;
        let (mut first, mut second) = (ask(), ask());
        tokio::select! {
            _ = until(later, later, &mut asked) => panic!("it is not time yet"),
            _ = async { (first.recv().await, second.recv().await) } => {}
        }

        let mut answer = ask();
        let ask = until(later, SystemTime::UNIX_EPOCH, &mut asked).await;
        assert!(ask.is_some());
        assert_eq!(answer.try_recv(), Err(mpsc::error::TryRecvError::Empty));
        let ask = until(SystemTime::now(), later, &mut asked).await;
        assert!(ask.is_none(), "it is time");
    }

    /// A site that no extractor understands.
    struct Changed;

    impl Extractor for Changed {
        fn id(&self) -> &'static str {
            "changed"
        }
        fn matches(&self, _: &Url) -> bool {
            true
        }
        fn extract<'a>(
            &'a self,
            _: &'a ExtractCx,
            _: &'a Url,
        ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
            Box::pin(async { Err(ExtractError::parse("changed", "nothing is where it was")) })
        }
    }

    /// Looks at the server when a page isn't understood, for as long as
    /// `patience` allows.
    fn sites(server: &Server, patience: Duration) -> Sites {
        // A test key: it exists for the length of one test.
        let key = SigningKey::from_pkcs8(&SigningKey::generate().unwrap()).unwrap();
        let sources = LiveSources {
            patches: Some(server.url_for(FILE)),
            scripts: None,
        };
        // Nothing gets there.
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-folder");
        let mut live = LiveFixes::new(vec![key.public()], sources, folder);
        live.look_again_after = Duration::ZERO;
        let net = NetConfig::default();
        let cx = ExtractCx::new(Net::new(&net).unwrap());
        let mut registry = Registry::new();
        registry.add(Changed);
        let mut sites = Sites::load(cx, registry, Some(&live), &net).unwrap();
        let shared = Arc::get_mut(&mut sites.0).unwrap();
        shared.fixes.as_mut().unwrap().patience = patience;
        sites
    }

    async fn is_not_understood(sites: &Sites) {
        let link = SourceRequest::new("https://site.example/1".parse().unwrap());
        let result = sites.extract(&link).await;
        assert!(
            matches!(result, Err(ExtractError::Parse { .. })),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn a_page_does_not_wait_for_ever() {
        let server = serve(ServerConfig::new(1)).await;
        // Nobody looks, and so nobody answers.
        let sites = sites(&server, Duration::from_millis(20));
        is_not_understood(&sites).await;
    }

    #[tokio::test]
    async fn one_look_is_for_all_who_wait() {
        let server = serve(ServerConfig::new(1)).await;
        server.add_body(FILE, b"not signed".to_vec(), "\"1\"");
        let gate = server.hold(FILE, 0);
        let sites = sites(&server, HOUR);
        let closing = watch::Sender::new(false);
        sites.keep_fresh(closing.subscribe());
        tokio::join!(
            is_not_understood(&sites),
            is_not_understood(&sites),
            is_not_understood(&sites),
            async {
                gate.holds(1).await;
                gate.open();
            }
        );
        assert_eq!(server.state.requests_to(FILE).len(), 1);
        assert!(sites.status().look_failed);
        is_not_understood(&sites).await;
        assert_eq!(server.state.requests_to(FILE).len(), 2);
    }

    #[tokio::test]
    async fn nobody_waits_for_a_look_that_the_shutdown_has_ended() {
        let server = serve(ServerConfig::new(1)).await;
        server.add_body(FILE, b"not signed".to_vec(), "\"1\"");
        let gate = server.hold(FILE, 0);
        let sites = sites(&server, HOUR);
        let closing = watch::Sender::new(false);
        sites.keep_fresh(closing.subscribe());
        tokio::join!(is_not_understood(&sites), async {
            gate.holds(1).await;
            closing.send_replace(true);
        });
        assert_eq!(sites.status().looked_at, None);
        // Nor is there anybody to ask later.
        is_not_understood(&sites).await;
    }
}
