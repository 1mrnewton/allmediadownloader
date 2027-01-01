//! Looking for newer signed files: at the start, every few hours after that,
//! and when a page isn't understood.
//!
//! Each of the two files has looks of its own, with their own pauses: they may
//! be on different servers, and one that is slow or missing is no reason to
//! keep the other from being used. One task does all of it ([`keep_fresh`]).
//! So there is one look at a time for each file, and nobody who stops waiting
//! for a look stops the look.
//!
//! When the last look was, and what the server said to it, is kept beside the
//! cached file. A command that runs for a second goes by what the one before
//! it was told, and so does every other program with that folder.

use std::{
    convert::Infallible,
    hash::{BuildHasher, RandomState},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use allmedia_extract::{ExtractCx, Registry};
use allmedia_net::{Net, NetConfig, NetError, RetryPolicy};
use allmedia_patches::{
    Config, Content, Error, Fetcher, Look, Patches, Payload, Published, Refresh, Version,
};
use allmedia_scripts::{Limits, Payload as ScriptsPayload, Scripts, with_scripts};
use tokio::{
    sync::{mpsc, watch},
    task::spawn_blocking,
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
    /// [`GLANCE`], but in a test.
    glance: Duration,
    /// The clock on the wall, but in a test.
    now: Box<dyn Fn() -> SystemTime + Send + Sync>,
}

/// The last look at a source, by this program or by another one, and how long
/// to wait after it.
struct Last {
    look: Look,
    pause: Duration,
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
    leave_alone: Duration,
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
                glance: GLANCE,
                now: Box::new(SystemTime::now),
            },
            patience: PATIENCE,
        })
    }

    /// Takes into use what an earlier run left. Makes no request.
    pub(super) fn load_cached(&self) {
        self.patches.load_cached();
        self.scripts.load_cached();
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
        // What a look has left half done is as if it had not begun, but for
        // the note that it has.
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

    /// Blocks for as long as it takes to read two small files.
    fn load_cached(&self) {
        let loaded = self.fetcher.load_cached();
        if loaded.is_err() {
            // Like a page that isn't understood, this is a reason to look
            // sooner: it puts the cache right. Nobody waits for the answer.
            let _ = self.ask.send(mpsc::channel(1).0);
        }
        cached(loaded);
    }

    async fn look_again_and_again(&self, shared: &Shared, fixes: &Fixes) {
        let Some(mut asked) = lock(&self.asked).take() else {
            return;
        };
        let pace = &fixes.pace;
        let mut ask = None;
        // By an earlier run, or by another program.
        let look = self.fetcher.last_look().await;
        let mut last = look.map(|look| self.has_looked(look, pace));
        loop {
            if let Some(last) = &mut last {
                ask = self.rest(last, ask, &mut asked, pace).await;
                if let Some(look) = self.look_of_another(last, pace).await {
                    self.take_from_cache(shared, fixes).await;
                    *last = self.has_looked(look, pace);
                    continue;
                }
            }
            let failures = last.map_or(0, |last| last.look.failures);
            let look = self.look(failures, shared, fixes).await;
            last = Some(self.has_looked(look, pace));
            // This look is for everybody who has asked by now.
            ask = None;
            while asked.try_recv().is_ok() {}
        }
    }

    /// Fetches the file if there is a newer one, which is in use from then on.
    /// `failures` are those in a row before this look.
    async fn look(&self, failures: u32, shared: &Shared, fixes: &Fixes) -> Look {
        // Kept as one that has failed until it is over. A command may end
        // before the server has answered, and if nothing told the next one,
        // it would ask again.
        let begun = Look {
            at: (fixes.pace.now)(),
            is_over: false,
            failures: failures.saturating_add(1),
            leave_alone: Duration::ZERO,
        };
        self.keep(begun).await;
        let outcome = judge(self.fetcher.refresh().await);
        if outcome.is_new {
            // Whatever becomes of the other file.
            shared.take_over(fixes);
        }
        let over = Look {
            at: (fixes.pace.now)(),
            is_over: true,
            failures: if outcome.failed { begun.failures } else { 0 },
            leave_alone: outcome.leave_alone,
        };
        self.keep(over).await
    }

    /// For the other programs and the next start. Returns what counts: another
    /// program may have been told to leave the server alone.
    async fn keep(&self, look: Look) -> Look {
        self.fetcher.keep_look(look).await.unwrap_or_else(|e| {
            info!(kind = %P::KIND, "couldn't keep when a signed file was looked for: {e}");
            look
        })
    }

    /// For whoever wants to show it. One that is not over is not told.
    fn tell(&self, look: Look) {
        if look.is_over {
            *lock(&self.last_look) = Some(LastLook {
                at: look.at,
                failed: look.failures > 0,
            });
        }
    }

    /// Whatever the look was, it is the last one from now on.
    fn has_looked(&self, look: Look, pace: &Pace) -> Last {
        self.tell(look);
        let pause = pause(look.failures, look.leave_alone, pace.every, luck());
        debug!(kind = %P::KIND, ?look, ?pause, "the next look for a newer signed file");
        Last { look, pause }
    }

    /// Waits until the next look is due, or until somebody asks for one and it
    /// may be sooner. Who asks too soon has an answer at once.
    async fn rest(
        &self,
        last: &mut Last,
        mut ask: Option<Ask>,
        asked: &mut mpsc::UnboundedReceiver<Ask>,
        pace: &Pace,
    ) -> Option<Ask> {
        loop {
            let now = (pace.now)();
            if last.look.at > now {
                // The clock was set back since. How long ago the look was,
                // nobody can tell any more, so all of the pause counts from
                // now. For the others too: each call of the command line would
                // begin anew otherwise. The pause is worked out again, as one
                // of the others may have been told to leave the server alone.
                last.look.at = now;
                *last = self.has_looked(self.keep(last.look).await, pace);
            }
            let since = now.duration_since(last.look.at).unwrap_or_default();
            let left = last.pause.saturating_sub(since);
            if left.is_zero() || (ask.is_some() && since >= last.may_be_sooner(pace)) {
                return ask;
            }
            ask = None;
            tokio::select! {
                () = sleep(left.min(pace.glance)) => {}
                Some(next) = asked.recv() => ask = Some(next),
            }
        }
    }

    /// If there was one after `last`, or if the server still wants to be left
    /// alone since.
    async fn look_of_another(&self, last: &Last, pace: &Pace) -> Option<Look> {
        let mut look = self.fetcher.last_look().await?;
        let now = (pace.now)();
        if look.at > now {
            // The clock was set back since. As in `rest`, all of it counts
            // from now.
            look.at = now;
            return match self.fetcher.keep_look(look).await {
                Ok(look) => Some(look),
                // It will seem to be still to come the next time as well. So
                // what the server wants is waited for, but only once.
                Err(_) => (look.leave_alone > last.look.leave_alone).then_some(look),
            };
        }
        // Not only one that was later than `last`: when a clock is set back,
        // the other program may have noticed, and this one not.
        let since = now.duration_since(look.at).unwrap_or_default();
        let is_left_alone = look.leave_alone.min(LONGEST_PAUSE) > since;
        (look.at > last.look.at || is_left_alone).then_some(look)
    }

    /// Takes into use what another program has brought.
    async fn take_from_cache(&self, shared: &Shared, fixes: &Fixes) {
        let before = self.fetcher.current();
        let fetcher = self.fetcher.clone();
        let loaded = spawn_blocking(move || fetcher.load_cached()).await;
        match loaded {
            Ok(Ok(file)) if file.is_none() || file == before => {}
            Ok(loaded) => {
                let is_new = loaded.is_ok();
                cached(loaded);
                if is_new {
                    shared.take_over(fixes);
                }
            }
            // The runtime is shutting down.
            Err(_) => {}
        }
    }
}

impl Last {
    /// How long after it somebody who asks makes the app look again.
    fn may_be_sooner(&self, pace: &Pace) -> Duration {
        // One that was ended in the middle has brought nothing. If that comes
        // again, it is the server that takes too long.
        let was_cut_short = !self.look.is_over && self.look.failures <= 1;
        let pause = match was_cut_short {
            true => Duration::ZERO,
            false => pace.again_after,
        };
        pause.max(self.look.leave_alone).min(LONGEST_PAUSE)
    }
}

/// How long to wait after a look. `failures` are those in a row up to this
/// one. `luck`, from 0 to 1, spreads the apps out: up to a sixth is added.
fn pause(failures: u32, leave_alone: Duration, every: Duration, luck: f64) -> Duration {
    let every = every.min(LONGEST_PAUSE);
    let pause = match failures.checked_sub(1) {
        None => every,
        Some(before) => FIRST_PAUSE
            .saturating_mul(2_u32.saturating_pow(before))
            .min(every),
    };
    let pause = pause.max(leave_alone.min(LONGEST_PAUSE));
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
                Error::NotNow { after, .. } => (*after).min(LONGEST_PAUSE),
                _ => Duration::ZERO,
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
    use allmedia_engine::SourceRequest;
    use allmedia_extract::{BoxFuture, ExtractError, Extraction, Extractor, Url};
    use allmedia_signed::{Kind, SigningKey};
    use allmedia_testkit::{
        Gate, Page, PageServer, Server, ServerConfig, serve, serve_pages_logged,
    };

    use super::*;
    use crate::{
        live::{LiveSources, Sites},
        torrents::test_dir::TestDir,
    };

    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(60 * 60);
    const FILE: &str = "/patches.signed";

    #[test]
    fn pauses_grow_with_the_failures() {
        let pause = |failures| pause(failures, Duration::ZERO, 6 * HOUR, 0.0);
        assert_eq!(pause(0), 6 * HOUR);
        let minutes = [5, 10, 20, 40, 80, 160, 320, 360, 360];
        for (failures, minutes) in (1..).zip(minutes) {
            assert_eq!(pause(failures), minutes * MINUTE, "{failures}");
        }
        assert_eq!(pause(u32::MAX), 6 * HOUR);
    }

    #[test]
    fn a_pause_is_as_long_as_the_server_wants_but_no_longer_than_a_week() {
        let wanted = |after| pause(1, after, 6 * HOUR, 0.0);
        assert_eq!(wanted(MINUTE), 5 * MINUTE);
        assert_eq!(wanted(9 * HOUR), 9 * HOUR);
        assert_eq!(wanted(Duration::MAX), LONGEST_PAUSE);
        assert_eq!(pause(0, Duration::ZERO, Duration::MAX, 0.0), LONGEST_PAUSE);
    }

    #[test]
    fn luck_adds_up_to_a_sixth() {
        assert_eq!(
            pause(0, Duration::ZERO, 6 * HOUR, 0.5),
            6 * HOUR + 30 * MINUTE
        );
        assert_eq!(pause(0, Duration::ZERO, 6 * HOUR, 1.0), 7 * HOUR);
        assert_eq!(pause(1, HOUR, 6 * HOUR, 1.0), HOUR + 10 * MINUTE);
        let luck: Vec<f64> = (0..50).map(|_| luck()).collect();
        assert!(luck.iter().all(|luck| (0.0..=1.0).contains(luck)));
        assert!(luck.iter().any(|other| *other != luck[0]), "{luck:?}");
    }

    /// A clock on the wall that stands still until it is set.
    #[derive(Clone)]
    struct Wall(Arc<Mutex<(SystemTime, usize)>>);

    impl Wall {
        fn new() -> Self {
            let start = SystemTime::UNIX_EPOCH + 24 * 20_000 * HOUR;
            Self(Arc::new(Mutex::new((start, 0))))
        }

        fn now(&self) -> SystemTime {
            let (now, reads) = &mut *lock(&self.0);
            *reads += 1;
            *now
        }

        fn goes_on(&self, time: Duration) {
            lock(&self.0).0 += time;
        }

        fn is_set_back(&self, time: Duration) {
            lock(&self.0).0 -= time;
        }

        /// Waits until the app has read it a few times more. If it was time
        /// for a look, the server was asked by then: up to the end of a look
        /// it is read four times, and an app that was just dropped may read it
        /// once more, too.
        async fn is_read(&self) {
            let reads = || lock(&self.0).1;
            let enough = reads() + 8;
            while reads() < enough {
                sleep(Duration::from_millis(1)).await;
            }
        }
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

    /// What an app has that outlives it, and its clock.
    struct Place {
        folder: TestDir,
        /// A test key: it exists for the length of one test.
        key: SigningKey,
        wall: Wall,
        /// How long a page waits for a look.
        patience: Duration,
        again_after: Duration,
    }

    /// The app while it runs. It ends when this is dropped.
    struct App {
        sites: Sites,
        closing: watch::Sender<bool>,
    }

    impl Drop for App {
        fn drop(&mut self) {
            self.closing.send_replace(true);
        }
    }

    impl Place {
        /// A page waits for as long as it takes here, and a look may follow
        /// another one at once.
        fn new(name: &str) -> Self {
            Self {
                folder: TestDir::new(&format!("live-{name}")),
                key: SigningKey::from_pkcs8(&SigningKey::generate().unwrap()).unwrap(),
                wall: Wall::new(),
                patience: HOUR,
                again_after: Duration::ZERO,
            }
        }

        /// Fetches one file, from `source`.
        fn sites(&self, source: Url) -> Sites {
            let sources = LiveSources {
                patches: Some(source),
                scripts: None,
            };
            let mut live = LiveFixes::new(vec![self.key.public()], sources, &*self.folder);
            live.look_again_after = self.again_after;
            let net = NetConfig::default();
            let cx = ExtractCx::new(Net::new(&net).unwrap());
            let mut registry = Registry::new();
            registry.add(Changed);
            let mut sites = Sites::load(cx, registry, Some(&live), &net).unwrap();
            let shared = Arc::get_mut(&mut sites.0).unwrap();
            let fixes = shared.fixes.as_mut().unwrap();
            fixes.patience = self.patience;
            fixes.pace.glance = Duration::from_millis(1);
            let wall = self.wall.clone();
            fixes.pace.now = Box::new(move || wall.now());
            sites
        }

        fn start(&self, source: Url) -> App {
            let sites = self.sites(source);
            let closing = watch::Sender::new(false);
            sites.keep_fresh(closing.subscribe());
            App { sites, closing }
        }

        /// Another program with the folder was told at `at` to leave the
        /// server alone for a day.
        async fn another_was_told(&self, source: Url, at: SystemTime) {
            let net = Net::new(&NetConfig::default()).unwrap();
            let app = "0.1.0".parse().unwrap();
            let mut config = Config::new(net, &*self.folder, app);
            config.source = Some(source);
            let look = Look {
                at,
                is_over: true,
                failures: 1,
                leave_alone: DAY,
            };
            let kept = Fetcher::<Payload>::new(config).keep_look(look).await;
            assert_eq!(kept.unwrap(), look);
        }
    }

    impl App {
        async fn has_looked(&self) {
            while self.sites.status().looked_at.is_none() {
                sleep(Duration::from_millis(1)).await;
            }
        }
    }

    async fn is_not_understood(sites: &Sites) {
        let link = SourceRequest::new("https://site.example/1".parse().unwrap());
        let result = sites.extract(&link).await;
        assert!(
            matches!(result, Err(ExtractError::Parse { .. })),
            "{result:?}"
        );
    }

    /// A server on which the file is not signed, and is held back.
    async fn held() -> (Server, Gate) {
        let server = serve(ServerConfig::new(1)).await;
        server.add_body(FILE, b"not signed".to_vec(), "\"1\"");
        let gate = server.hold(FILE, 0);
        (server, gate)
    }

    fn looks(server: &Server) -> usize {
        server.state.requests_to(FILE).len()
    }

    /// A server that has no such file.
    async fn nothing_there() -> (PageServer, Url) {
        let server = serve_pages_logged(Vec::new()).await;
        let source = format!("{}{FILE}", server.base).parse().unwrap();
        (server, source)
    }

    #[tokio::test]
    async fn a_page_does_not_wait_for_ever() {
        let (server, _gate) = held().await;
        let mut place = Place::new("patience");
        place.patience = Duration::from_millis(20);
        // Nobody looks, and so nobody answers.
        is_not_understood(&place.sites(server.url_for(FILE))).await;
        assert_eq!(looks(&server), 0);
    }

    #[tokio::test]
    async fn one_look_is_for_all_who_wait() {
        let (server, gate) = held().await;
        let place = Place::new("all");
        let app = place.start(server.url_for(FILE));
        tokio::join!(
            is_not_understood(&app.sites),
            is_not_understood(&app.sites),
            is_not_understood(&app.sites),
            async {
                gate.holds(1).await;
                gate.open();
            }
        );
        assert_eq!(looks(&server), 1);
        assert!(app.sites.status().look_failed);
        is_not_understood(&app.sites).await;
        assert_eq!(looks(&server), 2);
    }

    #[tokio::test]
    async fn nobody_waits_for_a_look_that_the_shutdown_has_ended() {
        let (server, gate) = held().await;
        let place = Place::new("shutdown");
        let app = place.start(server.url_for(FILE));
        tokio::join!(is_not_understood(&app.sites), async {
            gate.holds(1).await;
            app.closing.send_replace(true);
        });
        assert_eq!(app.sites.status().looked_at, None);
        // Nor is there anybody to ask later.
        is_not_understood(&app.sites).await;
    }

    /// Without a failure: that there is no file is none.
    #[tokio::test]
    async fn the_next_look_comes_after_the_pause_or_for_a_page() {
        let (server, source) = nothing_there().await;
        let looks = || server.requests_to(FILE).len();
        let mut place = Place::new("pause");
        place.again_after = 5 * MINUTE;
        let app = place.start(source);
        app.has_looked().await;
        assert!(!app.sites.status().look_failed);
        place.wall.goes_on(6 * HOUR - MINUTE);
        place.wall.is_read().await;
        assert_eq!(looks(), 1);
        place.wall.goes_on(HOUR + MINUTE);
        place.wall.is_read().await;
        assert_eq!(looks(), 2);

        is_not_understood(&app.sites).await;
        place.wall.goes_on(4 * MINUTE);
        is_not_understood(&app.sites).await;
        assert_eq!(looks(), 2, "too soon");
        place.wall.goes_on(MINUTE);
        is_not_understood(&app.sites).await;
        assert_eq!(looks(), 3);
    }

    #[tokio::test]
    async fn a_start_goes_by_the_last_look() {
        let (server, source) = nothing_there().await;
        let looks = || server.requests_to(FILE).len();
        let place = Place::new("start");
        place.start(source.clone()).has_looked().await;
        for _ in 0..3 {
            let app = place.start(source.clone());
            app.has_looked().await;
            place.wall.is_read().await;
            assert_eq!(app.sites.status().looked_at, Some(20_000 * 86_400_000));
        }
        assert_eq!(looks(), 1);
        place.wall.goes_on(7 * HOUR);
        let app = place.start(source);
        place.wall.is_read().await;
        assert_eq!(looks(), 2);
        drop(app);
    }

    /// It was ahead at the start, as on a computer with two systems, and is
    /// put right. Once by hours, once by a year.
    #[tokio::test]
    async fn a_clock_that_is_set_back_costs_no_more_than_one_pause() {
        for back in [8 * HOUR, 365 * 24 * HOUR] {
            let (server, source) = nothing_there().await;
            let looks = || server.requests_to(FILE).len();
            let mut place = Place::new("back");
            place.again_after = 5 * MINUTE;
            let app = place.start(source.clone());
            app.has_looked().await;

            // For a page as for the next look.
            place.wall.is_set_back(back);
            is_not_understood(&app.sites).await;
            assert_eq!(looks(), 1, "too soon, for all anybody knows");
            place.wall.goes_on(5 * MINUTE);
            is_not_understood(&app.sites).await;
            assert_eq!(looks(), 2);

            place.wall.is_set_back(back);
            place.wall.is_read().await;
            let looked_at = app.sites.status().looked_at;
            assert_eq!(looked_at, Some(crate::live::unix_ms(place.wall.now())));
            place.wall.goes_on(6 * HOUR - MINUTE);
            place.wall.is_read().await;
            assert_eq!(looks(), 2);
            place.wall.goes_on(HOUR + MINUTE);
            place.wall.is_read().await;
            assert_eq!(looks(), 3);
            // To its end. One that was cut short would count as a failure.
            let now = crate::live::unix_ms(place.wall.now());
            while app.sites.status().looked_at != Some(now) {
                sleep(Duration::from_millis(1)).await;
            }
            drop(app);

            // While no app runs. Each start is a short one, as those of the
            // command line are.
            place.wall.is_set_back(back);
            for hours in [0, 3, 2] {
                place.wall.goes_on(hours * HOUR);
                let _app = place.start(source.clone());
                place.wall.is_read().await;
                assert_eq!(looks(), 3);
            }
            place.wall.goes_on(2 * HOUR);
            let _app = place.start(source);
            place.wall.is_read().await;
            assert_eq!(looks(), 4);
        }
    }

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    /// Program and server for the next tests: the program has looked once, and
    /// an hour later another one was told to leave the server alone for a day.
    async fn told_to_another(name: &str) -> (Place, App, PageServer) {
        let (server, source) = nothing_there().await;
        let mut place = Place::new(name);
        place.again_after = 5 * MINUTE;
        let app = place.start(source.clone());
        app.has_looked().await;
        place.wall.goes_on(HOUR);
        place.another_was_told(source, place.wall.now()).await;
        (place, app, server)
    }

    /// Nothing is asked in the day from now, neither by itself nor for a page.
    /// Then it is.
    async fn leaves_the_server_alone_for_a_day(place: &Place, app: &App, server: &PageServer) {
        let looks = || server.requests_to(FILE).len();
        let mut passed = Duration::ZERO;
        for until in [Duration::ZERO, 6 * HOUR, 8 * HOUR, DAY - MINUTE] {
            place.wall.goes_on(until - passed);
            passed = until;
            place.wall.is_read().await;
            is_not_understood(&app.sites).await;
            assert_eq!(looks(), 1, "after {until:?}");
        }
        place.wall.goes_on(MINUTE);
        is_not_understood(&app.sites).await;
        assert_eq!(looks(), 2);
    }

    /// The clock is set back to before the last look of this program, which
    /// sees it by that. `rest` and `look_of_another` both see to this, and
    /// either is enough here. The next test is for `rest` alone.
    #[tokio::test]
    async fn what_another_was_told_counts_when_the_clock_is_set_back() {
        let (place, app, server) = told_to_another("told").await;
        place.wall.is_set_back(2 * HOUR);
        leaves_the_server_alone_for_a_day(&place, &app, &server).await;
    }

    /// Not the pause from before, which was too short: it is what another
    /// program was told that counts.
    #[tokio::test]
    async fn the_pause_is_worked_out_again_when_the_clock_is_set_back() {
        let (server, source) = nothing_there().await;
        let place = Place::new("pause-again");
        let sites = place.sites(source.clone());
        let fixes = sites.0.fixes.as_ref().unwrap();
        let (file, pace) = (&fixes.patches, &fixes.pace);
        let at = place.wall.now();
        let look = Look {
            at,
            is_over: true,
            failures: 0,
            leave_alone: Duration::ZERO,
        };
        let mut last = file.has_looked(look, pace);
        assert!(last.pause <= 7 * HOUR, "{:?}", last.pause);
        place.another_was_told(source, at + HOUR).await;

        place.wall.is_set_back(2 * HOUR);
        let (_ask, mut asked) = mpsc::unbounded_channel();
        tokio::select! {
            _ = file.rest(&mut last, None, &mut asked, pace) => panic!("no look is due"),
            () = place.wall.is_read() => {}
        }
        assert_eq!(last.look.at, at - 2 * HOUR);
        assert_eq!(last.look.leave_alone, DAY);
        assert!(last.pause >= DAY, "{:?}", last.pause);
        assert_eq!(server.requests_to(FILE).len(), 0);
    }

    /// The clock is set back to before what the other one was told, and not to
    /// before the last look of this program.
    #[tokio::test]
    async fn what_another_was_told_a_minute_from_now_counts() {
        let (place, app, server) = told_to_another("told-later").await;
        place.wall.is_set_back(MINUTE);
        leaves_the_server_alone_for_a_day(&place, &app, &server).await;
    }

    /// The other one has seen that the clock was set back, and put its note
    /// right. This one slept, and by now it is later than its own last look.
    #[tokio::test]
    async fn what_another_was_told_before_the_last_look_counts() {
        let (server, source) = nothing_there().await;
        let mut place = Place::new("told-before");
        place.again_after = 5 * MINUTE;
        let app = place.start(source.clone());
        app.has_looked().await;
        let before = place.wall.now() - MINUTE;
        place.another_was_told(source, before).await;
        place.wall.goes_on(DAY - 2 * MINUTE);
        is_not_understood(&app.sites).await;
        assert_eq!(server.requests_to(FILE).len(), 1);
        place.wall.goes_on(MINUTE);
        is_not_understood(&app.sites).await;
        assert_eq!(server.requests_to(FILE).len(), 2);
    }

    /// A folder in which nothing can be made, until this is dropped.
    #[cfg(unix)]
    struct ReadOnly<'a>(&'a std::path::Path);

    #[cfg(unix)]
    impl<'a> ReadOnly<'a> {
        fn new(folder: &'a std::path::Path) -> Self {
            let folder = Self(folder);
            folder.allow(0o555);
            folder
        }

        fn allow(&self, mode: u32) {
            let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
            std::fs::set_permissions(self.0, mode).unwrap();
        }
    }

    #[cfg(unix)]
    impl Drop for ReadOnly<'_> {
        fn drop(&mut self) {
            self.allow(0o755);
        }
    }

    /// As on a disk that is full: the note can't be put right.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_note_that_can_not_be_changed_costs_no_more_than_one_pause() {
        for (told, pause) in [(false, 7 * HOUR), (true, DAY + 4 * HOUR)] {
            let (server, source) = nothing_there().await;
            let looks = || server.requests_to(FILE).len();
            let place = Place::new("read-only");
            let app = place.start(source.clone());
            app.has_looked().await;
            if told {
                place.wall.goes_on(HOUR);
                place.another_was_told(source, place.wall.now()).await;
            }
            let _read_only = ReadOnly::new(&place.folder);
            place.wall.is_set_back(100 * DAY);
            place.wall.is_read().await;
            place.wall.goes_on(6 * HOUR - MINUTE);
            place.wall.is_read().await;
            assert_eq!(looks(), 1);
            // It finds the note once the pause of its own is over.
            place.wall.goes_on(HOUR + MINUTE);
            place.wall.is_read().await;
            assert_eq!(looks(), if told { 1 } else { 2 });
            place.wall.goes_on(pause);
            place.wall.is_read().await;
            assert_eq!(looks(), if told { 2 } else { 3 });
        }
    }

    /// Of a command that has done its work before the server answers.
    #[tokio::test]
    async fn a_look_that_was_cut_short_counts_as_one_that_failed() {
        let (server, gate) = held().await;
        let source = || server.url_for(FILE);
        let mut place = Place::new("cut-short");
        place.again_after = 5 * MINUTE;
        let cut_short = async |place: &Place, held| {
            let app = place.start(source());
            gate.holds(held).await;
            drop(app);
        };
        cut_short(&place, 1).await;
        for _ in 0..3 {
            let app = place.start(source());
            place.wall.is_read().await;
            assert_eq!(app.sites.status().looked_at, None);
        }
        assert_eq!(looks(&server), 1);

        // It has brought nothing, so a page needn't wait for the next one. If
        // the server is as slow as that again, it has to.
        let app = place.start(source());
        tokio::select! {
            () = is_not_understood(&app.sites) => panic!("the answer is held"),
            () = gate.holds(2) => {}
        }
        drop(app);
        let app = place.start(source());
        is_not_understood(&app.sites).await;
        drop(app);
        assert_eq!(looks(&server), 2);
        place.wall.goes_on(12 * MINUTE);
        cut_short(&place, 3).await;
        place.wall.goes_on(19 * MINUTE);
        let app = place.start(source());
        place.wall.is_read().await;
        assert_eq!(looks(&server), 3, "the pauses grow");
        drop(app);
    }

    /// Two programs with one folder.
    #[tokio::test]
    async fn what_a_server_wants_holds_for_every_program() {
        let busy = Page::new(FILE, "text/plain", "busy").with_status(503);
        let server = serve_pages_logged(vec![busy.with_header("Retry-After", "86400")]).await;
        let source: Url = format!("{}{FILE}", server.base).parse().unwrap();
        let looks = || server.requests_to(FILE).len();
        let place = Place::new("wants");
        let one = place.start(source.clone());
        one.has_looked().await;
        let two = place.start(source.clone());
        two.has_looked().await;
        for hours in [0, 1, 22] {
            place.wall.goes_on(hours * HOUR);
            is_not_understood(&one.sites).await;
            is_not_understood(&two.sites).await;
            let three = place.start(source.clone());
            is_not_understood(&three.sites).await;
            assert!(three.sites.status().look_failed);
        }
        assert_eq!(looks(), 1);
        place.wall.goes_on(HOUR);
        is_not_understood(&one.sites).await;
        assert_eq!(looks(), 2);
        is_not_understood(&two.sites).await;
        assert_eq!(looks(), 2, "it was told to the other one");
    }

    #[tokio::test]
    async fn what_another_program_has_brought_is_used_without_a_request() {
        let server = serve(ServerConfig::new(1)).await;
        let mut place = Place::new("brought");
        place.again_after = 5 * MINUTE;
        let publish = |number: u64| {
            let file = place.key.sign(Kind::Patches, number, br#"{"patches": {}}"#);
            server.add_body(FILE, file.unwrap(), &format!("\"{number}\""));
        };
        publish(1);
        let one = place.start(server.url_for(FILE));
        one.has_looked().await;
        let two = place.start(server.url_for(FILE));
        two.has_looked().await;
        assert_eq!(looks(&server), 1);

        publish(2);
        place.wall.goes_on(5 * MINUTE);
        is_not_understood(&one.sites).await;
        assert_eq!(one.sites.status().patches, Some(2));
        assert_eq!(two.sites.status().patches, Some(1));
        is_not_understood(&two.sites).await;
        assert_eq!(two.sites.status().patches, Some(2));
        assert_eq!(looks(&server), 2);
    }

    /// The next look would only come hours later otherwise.
    #[tokio::test]
    async fn a_damaged_cache_is_a_reason_to_look_sooner() {
        let server = serve(ServerConfig::new(1)).await;
        let place = Place::new("damaged");
        let file = place.key.sign(Kind::Patches, 1, br#"{"patches": {}}"#);
        server.add_body(FILE, file.unwrap(), "\"1\"");
        place.start(server.url_for(FILE)).has_looked().await;
        std::fs::write(place.folder.join("patches.signed"), "damaged").unwrap();
        let app = place.start(server.url_for(FILE));
        while app.sites.status().patches.is_none() {
            sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(looks(&server), 2);
    }
}
