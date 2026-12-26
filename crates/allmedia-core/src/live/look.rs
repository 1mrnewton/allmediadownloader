//! Looking for newer signed files: at the start, every few hours after that,
//! and when a page isn't understood.
//!
//! One task does all of it ([`keep_fresh`]), so there is one look at a time,
//! and nobody who stops waiting for a look stops the look.

use std::{
    hash::{BuildHasher, RandomState},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use allmedia_extract::{ExtractCx, Registry};
use allmedia_net::{Net, NetConfig, NetError, RetryPolicy};
use allmedia_patches::{Config, Content, Error, Patches, Payload, Published, Refresh, Version};
use allmedia_scripts::{Limits, Payload as ScriptsPayload, ScriptFetcher, Scripts, with_scripts};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{sleep, timeout},
};
use tracing::{debug, info, warn};

use super::{LastLook, LiveFixes, Reader, Shared, lock};
use crate::source::raised;

/// The pause after the first look that fails. It doubles with each one after
/// that, up to [`LiveFixes::look_every`].
const FIRST_PAUSE: Duration = Duration::from_secs(5 * 60);

/// No pause is longer, whatever a server or the app's own setting says.
const LONGEST_PAUSE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How long a page that isn't understood waits for a look. It has failed
/// already; a server that says nothing should not keep that from the user.
const PATIENCE: Duration = Duration::from_secs(10);

/// The longest single sleep. The clock on the wall goes on while the computer
/// sleeps, but timers don't, so it is looked at now and then.
const GLANCE: Duration = Duration::from_secs(10 * 60);

/// Somebody waits for a look. Its end is the answer.
type Ask = oneshot::Sender<()>;

/// The signed files, and what they repair.
pub(super) struct Fixes {
    patches: Patches,
    scripts: ScriptFetcher,
    app: Version,
    /// The built-in extractors. A file of scripts replaces the one before it,
    /// so it is always put in front of these.
    base: Registry,
    /// Without any values.
    cx: ExtractCx,
    look_every: Duration,
    look_again_after: Duration,
    patience: Duration,
    ask: mpsc::UnboundedSender<Ask>,
    /// Until [`keep_fresh`] takes it. Gone from the start if there is nowhere
    /// to look.
    asked: Mutex<Option<mpsc::UnboundedReceiver<Ask>>>,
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
        let sources = &live.sources;
        let can_look =
            !live.keys.is_empty() && (sources.patches.is_some() || sources.scripts.is_some());
        let (ask, asked) = mpsc::unbounded_channel();
        Ok(Self {
            patches: Patches::new(config(&sources.patches)),
            scripts: ScriptFetcher::new(config(&sources.scripts)),
            app,
            base: base.clone(),
            cx: cx.clone(),
            look_every: live.look_every,
            look_again_after: live.look_again_after,
            patience: PATIENCE,
            ask,
            asked: Mutex::new(can_look.then_some(asked)),
        })
    }

    /// Takes into use what an earlier run left. Makes no request.
    pub(super) fn load_cached(&self) {
        cached(self.patches.load_cached());
        cached(self.scripts.load_cached());
    }

    /// What to read pages with, by the files in use.
    pub(super) fn reader(&self) -> Reader {
        let (patches, scripts) = (self.patches.current(), self.scripts.current());
        let registry = match &scripts {
            Some(file) => {
                let scripts = Scripts::from(&**file);
                with_scripts(&scripts, self.app, &self.base, Limits::default())
            }
            None => self.base.clone(),
        };
        Reader {
            cx: self.cx.clone().with_patches(self.patches.values()),
            registry,
            patches: patches.map(|file| file.serial()),
            scripts: scripts.map(|file| file.serial()),
        }
    }

    /// Waits for a look, but not for long. If the last one was a moment ago,
    /// or the server wants to be left alone, that is over at once.
    pub(super) async fn look_now(&self) {
        let (ask, answer) = oneshot::channel();
        if self.ask.send(ask).is_ok() {
            let _ = timeout(self.patience, answer).await;
        }
    }

    async fn look(&self) -> Outcome {
        let (patches, scripts) = tokio::join!(self.patches.refresh(), self.scripts.refresh());
        judge(patches).and(judge(scripts))
    }
}

impl Outcome {
    fn and(self, other: Self) -> Self {
        Self {
            is_new: self.is_new || other.is_new,
            failed: self.failed || other.failed,
            leave_alone: self.leave_alone.max(other.leave_alone),
        }
    }
}

/// Looks for newer files until `closing` is raised, in a task of its own.
pub(super) fn keep_fresh(shared: &Arc<Shared>, mut closing: watch::Receiver<bool>) {
    let Some(fixes) = &shared.fixes else {
        return;
    };
    let Some(asked) = lock(&fixes.asked).take() else {
        return;
    };
    let shared = shared.clone();
    tokio::spawn(async move {
        // What is left half done by the end of a look is as if it had not
        // begun.
        tokio::select! {
            () = raised(&mut closing) => {}
            () = look_again_and_again(&shared, asked) => {}
        }
    });
}

async fn look_again_and_again(shared: &Shared, mut asked: mpsc::UnboundedReceiver<Ask>) {
    let Some(fixes) = &shared.fixes else {
        return;
    };
    let mut failures = 0;
    let mut ask = None;
    loop {
        let look = fixes.look().await;
        if look.is_new {
            shared.take_over(fixes);
        }
        failures = if look.failed { failures + 1 } else { 0 };
        let now = SystemTime::now();
        *lock(&shared.last_look) = LastLook {
            at: Some(now),
            failed: look.failed,
        };
        // This look is for everybody who has asked by now.
        drop(ask);
        while asked.try_recv().is_ok() {}

        let pause = pause(failures, look.leave_alone, fixes.look_every, luck());
        debug!(failures, ?pause, "the next look for newer signed files");
        let leave_alone = look.leave_alone.unwrap_or_default();
        let not_before = now + fixes.look_again_after.max(leave_alone).min(LONGEST_PAUSE);
        ask = until(now + pause, not_before, &mut asked).await;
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
