//! New versions of the app (§5.23): when to look for one, what is shown of it,
//! its download, and the restart into it. `allmedia-update` does the work, and
//! this says when.
//!
//! What is found belongs to the app and not to a window. It is kept here, and
//! told to the two places that show it: the row in About and the banner of the
//! main window.
//!
//! Nothing of this is there without a key and an address ([`built_in`]), nor
//! where a package manager updates the app. Then [`begin`] does nothing, and
//! everything else in here finds that.
//!
//! The functions that the windows call wait for the end of the update they are
//! called from: what they change is told to the same windows.

mod built_in;
mod exchange;
mod pace;

use std::{
    future::pending,
    path::Path,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use allmedia_core::CoreHandle;
use allmedia_net::{Net, NetConfig, Url};
use allmedia_update::{
    Check, Config, Error, InstallError, News, Ready, Release, Running, Updates, Version,
};
use gpui::{App, AppContext, Context, Entity, Global, SharedString, Task, WeakEntity};
use tokio::{
    runtime::{Builder, Runtime},
    sync::watch,
    task::{AbortHandle, JoinHandle},
};
use tracing::{info, warn};

pub(crate) use self::exchange::Installer;
#[cfg(test)]
pub(crate) use self::exchange::{Doing, InPlace, Planned};
use self::{built_in::is_our_page, exchange::exchange, pace::Pace};
use crate::{
    crash::OpenLink,
    format::{self, Day},
    settings::{Row, Update},
    settings_window,
    view::{CheckForUpdates, MainView},
};

/// How often the clock is looked at, and with it whether a look is due.
pub(crate) const GLANCE: Duration = Duration::from_secs(10 * 60);

/// What this needs of the app.
pub(crate) struct Setup {
    pub(crate) core: CoreHandle,
    pub(crate) config: Config,
    pub(crate) running: Running,
    pub(crate) installer: Arc<dyn Installer>,
    pub(crate) now: Rc<dyn Fn() -> SystemTime>,
    /// Opens a page in the browser.
    pub(crate) open_page: OpenLink,
    /// The one way out, which saves.
    pub(crate) quit: Rc<dyn Fn(&mut App)>,
}

impl Setup {
    /// As the app is built. `data` is its data folder. `None` without a key and
    /// an address.
    pub(crate) fn here(data: &Path, core: CoreHandle, quit: Rc<dyn Fn(&mut App)>) -> Option<Self> {
        let source = built_in::source()?;
        let prepare = || -> Result<_, Box<dyn std::error::Error>> {
            let version: Version = env!("CARGO_PKG_VERSION").parse()?;
            let net = Net::new(&NetConfig::default())?;
            let mut config = Config::new(net, data.join("updates"), version.clone());
            (config.sources, config.keys) = (source.manifests, source.keys);
            Ok((config, Running::this(version)?))
        };
        let (config, running) = prepare()
            .inspect_err(|e| warn!("the app can't be updated: {e}"))
            .ok()?;
        Some(Self {
            core,
            config,
            installer: Arc::new(exchange::Real(running.clone())),
            running,
            now: Rc::new(SystemTime::now),
            open_page: Rc::new(|page, cx| cx.open_url(page)),
            quit,
        })
    }
}

/// A newer version than this one, for the banner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Newer {
    /// As people write it: `1.1`.
    pub(crate) version: SharedString,
    pub(crate) what: What,
    /// Whether there is a page that says what is new.
    pub(crate) has_notes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum What {
    /// It can be downloaded.
    Available,
    /// This copy of the app can't get or install it, and its user can.
    ByHand,
    /// It is downloaded. `is_busy`: and about to be installed.
    Ready { is_busy: bool },
}

/// What is known of a newer version.
struct Found {
    version: Version,
    what: What,
    /// The page that says what is new, if it is one to open.
    notes: Option<Url>,
    /// For the download.
    release: Option<Release>,
    /// The banner says it too. Not where this system is too old for it: its
    /// user would be told at every start, for good.
    in_banner: bool,
}

/// What was done last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Last {
    Nothing,
    Checking,
    Downloading {
        percent: u8,
    },
    Failed,
    /// There was nothing newer.
    UpToDate(SystemTime),
}

struct Keeper {
    setup: Setup,
    view: Entity<MainView>,
    updates: Updates,
    /// `allmedia-update` needs one, and gpui has none. `None` only at the end.
    runtime: Option<Runtime>,
    /// By the user's setting.
    is_automatic: bool,
    /// The app has started, and looks are allowed.
    is_up: bool,
    /// The user has asked for a look before that.
    is_wanted: bool,
    last: Last,
    found: Option<Found>,
    pace: Pace,
    /// The banners that were closed. They come back at the next start.
    closed: Vec<(Version, What)>,
    /// What is done now. Dropping it stops nobody but the one who waits.
    _work: Option<Task<()>>,
    /// Ends the look that goes on, or nothing.
    look: Option<AbortHandle>,
    _clock: Task<()>,
}

struct TheKeeper(Entity<Keeper>);
impl Global for TheKeeper {}

/// Looks for new versions from now on. Called once, when there are both windows'
/// keepers; `is_automatic` is the setting. The first look waits for the list, so
/// it is never in its way.
pub(crate) fn begin(
    setup: Option<Setup>,
    is_automatic: bool,
    view: &Entity<MainView>,
    cx: &mut App,
) {
    let Some(setup) = setup else {
        return;
    };
    if let Err(why @ (InstallError::PackageManager | InstallError::WrongSystem(None))) =
        setup.running.can_be_replaced()
    {
        info!("not looking for updates: {why}");
        return;
    }
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("allmedia-updates")
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(e) => return warn!("not looking for updates: {e}"),
    };
    let core = setup.core.clone();
    let keeper = cx.new(|cx| Keeper {
        updates: Updates::new(setup.config.clone()),
        setup,
        view: view.clone(),
        runtime: Some(runtime),
        is_automatic,
        is_up: false,
        is_wanted: false,
        last: Last::Nothing,
        found: None,
        pace: Pace::default(),
        closed: Vec::new(),
        _work: None,
        look: None,
        _clock: cx.spawn(async move |this: WeakEntity<Keeper>, cx| {
            if core.list().await.is_err() {
                return;
            }
            if this.update(cx, |this, cx| this.started(cx)).is_err() {
                return;
            }
            loop {
                cx.background_executor().timer(GLANCE).await;
                let looked = this.update(cx, |this, cx| {
                    this.look_if_due(cx);
                    // "today 14:02" is not true for ever.
                    this.tell(cx);
                });
                if looked.is_err() {
                    return;
                }
            }
        }),
    });
    cx.set_global(TheKeeper(keeper.clone()));
    cx.on_action(|_: &CheckForUpdates, cx| {
        settings_window::open(Some(Row::Version), cx);
        check(cx);
    });
    keeper.update(cx, |this, cx| this.tell(cx));
}

/// Whether the app looks for updates at all.
pub(crate) fn is_on(cx: &App) -> bool {
    cx.has_global::<TheKeeper>()
}

/// Looks now, because the user wants it.
pub(crate) fn check(cx: &mut App) {
    later(cx, Keeper::look);
}

/// Downloads what was found.
pub(crate) fn download(cx: &mut App) {
    later(cx, Keeper::download);
}

/// Installs what was downloaded, and starts it.
pub(crate) fn restart(cx: &mut App) {
    later(cx, Keeper::restart);
}

/// Opens the page with the newest release.
pub(crate) fn open_release_page(cx: &mut App) {
    later(cx, |this, cx| {
        (this.setup.open_page.clone())(&built_in::release_page(), cx);
    });
}

/// Opens the page that says what is new.
pub(crate) fn open_notes(cx: &mut App) {
    later(cx, |this, cx| {
        let notes = this.found.as_ref().and_then(|found| found.notes.clone());
        if let Some(notes) = notes {
            (this.setup.open_page.clone())(notes.as_str(), cx);
        }
    });
}

/// The user has closed the banner.
pub(crate) fn close_banner(cx: &mut App) {
    later(cx, |this, cx| {
        if let Some(found) = &this.found {
            this.closed.push((found.version.clone(), found.what));
        }
        this.tell(cx);
    });
}

/// The user's setting is this now.
pub(crate) fn set_automatic(is_automatic: bool, cx: &mut App) {
    later(cx, move |this, cx| {
        this.is_automatic = is_automatic;
        this.look_if_due(cx);
        if is_automatic && this.last == Last::Nothing {
            this.download(cx);
        }
    });
}

fn later(cx: &mut App, f: impl FnOnce(&mut Keeper, &mut Context<Keeper>) + 'static) {
    cx.defer(move |cx| {
        if let Some(TheKeeper(keeper)) = cx.try_global() {
            keeper.clone().update(cx, f);
        }
    });
}

impl Keeper {
    /// Runs something of `allmedia-update`, and gives its result to `then`. What
    /// it returns ends the work early.
    fn run<T: Send + 'static>(
        &mut self,
        work: impl Future<Output = T> + Send + 'static,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) -> Option<AbortHandle> {
        let work = self.spawn(work)?;
        let end = work.abort_handle();
        self._work = Some(cx.spawn(async move |this, cx| {
            // It is only an error if it has panicked, and the log has that.
            let Ok(result) = work.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| then(this, result, cx));
        }));
        Some(end)
    }

    fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Option<JoinHandle<T>> {
        Some(self.runtime.as_ref()?.spawn(work))
    }

    /// Whether something goes on that nothing else may cut short. A look is not
    /// that: see [`Self::leave_look`].
    fn is_at_work(&self) -> bool {
        let is_busy = |found: &Found| found.what == What::Ready { is_busy: true };
        !self.is_up
            || matches!(self.last, Last::Downloading { .. })
            || self.found.as_ref().is_some_and(is_busy)
    }

    /// Ends a look that goes on, as if it had never begun. It can take a minute
    /// for each address, and the user wants what was found before it. The next
    /// one is as due as this one was.
    fn leave_look(&mut self) {
        if self.last == Last::Checking {
            if let Some(look) = self.look.take() {
                look.abort();
            }
            self._work = None;
            self.last = Last::Nothing;
        }
    }

    // ---- the start ---------------------------------------------------------------

    /// The list is there: this version works. What the install has left over can
    /// go, and an update that an earlier run has downloaded is ready.
    fn started(&mut self, cx: &mut Context<Self>) {
        exchange::is_to_start_the_app(false);
        let (updates, running) = (self.updates.clone(), self.setup.running.clone());
        let work = async move {
            if let Err(e) = updates.clean_after(&running).await {
                warn!("what an update left over is still there: {e}");
            }
            ready_for(&updates, &running).await
        };
        self.run(work, cx, |this, ready, cx| {
            this.is_up = true;
            this.is_ready(ready, cx);
            if std::mem::take(&mut this.is_wanted) {
                this.look(cx);
            } else {
                this.look_if_due(cx);
            }
        });
    }

    /// What can be installed now, without a question to anybody.
    fn is_ready(&mut self, ready: Option<Ready>, cx: &mut Context<Self>) {
        let what = What::Ready { is_busy: false };
        self.found = ready.map(|ready| Found::new(ready.news().clone(), what));
        self.tell(cx);
    }

    // ---- looking -----------------------------------------------------------------

    fn look_if_due(&mut self, cx: &mut Context<Self>) {
        if self.is_automatic && self.pace.is_due((self.setup.now)()) {
            self.look(cx);
        }
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        self.is_wanted = !self.is_up;
        if self.is_at_work() || self.last == Last::Checking {
            return;
        }
        if self.pace.is_left_alone((self.setup.now)()) {
            info!("the server of the updates wants to be left alone");
            self.last = Last::Failed;
            return self.tell(cx);
        }
        self.last = Last::Checking;
        self.tell(cx);
        let (updates, running) = (self.updates.clone(), self.setup.running.clone());
        let work = async move {
            let check = updates.check().await;
            let why_not = running.can_be_replaced().err();
            // Also after a check that failed: what it offers may be gone.
            (check, ready_for(&updates, &running).await, why_not)
        };
        self.look = self.run(work, cx, |this, (check, ready, why_not), cx| {
            this.looked(check, ready, why_not, cx);
        });
    }

    fn looked(
        &mut self,
        check: Result<Check, Error>,
        ready: Option<Ready>,
        why_not: Option<InstallError>,
        cx: &mut Context<Self>,
    ) {
        let check = match check {
            Ok(check) => check,
            Err(e) => {
                self.has_failed("couldn't look for an update", &e);
                // What was ready is so all the same, and what was offered is,
                // too, unless it was ready.
                let was_ready = |found: &Found| matches!(found.what, What::Ready { .. });
                if ready.is_some() || self.found.as_ref().is_some_and(was_ready) {
                    self.is_ready(ready, cx);
                }
                return self.tell(cx);
            }
        };
        let now = (self.setup.now)();
        self.pace.has_looked(now);
        self.last = Last::Nothing;
        self.found = match check {
            Check::Off => None,
            Check::UpToDate => {
                self.last = Last::UpToDate(now);
                None
            }
            Check::Available(release) => {
                let is_ready = ready.is_some_and(|ready| ready.version == *release.version());
                let what = match why_not {
                    Some(why) => {
                        info!("this copy of the app can't be updated: {why:?}");
                        What::ByHand
                    }
                    None if is_ready => What::Ready { is_busy: false },
                    None => What::Available,
                };
                let news = release.news().clone();
                Some(Found {
                    release: Some(release),
                    ..Found::new(news, what)
                })
            }
            Check::TooOld(news) => {
                info!(version = %news.version, "this version is too old for the update");
                Some(Found::new(news, What::ByHand))
            }
            Check::NotForThisSystem(news, why) => {
                info!(version = %news.version, "the update does not run here: {why}");
                Some(Found {
                    in_banner: false,
                    ..Found::new(news, What::ByHand)
                })
            }
        };
        if self.is_automatic {
            self.download(cx);
        }
        self.tell(cx);
    }

    fn has_failed(&mut self, what: &str, e: &Error) {
        warn!("{what}: {e}");
        let asked = match e {
            Error::Net(e) => e.retry_after(),
            _ => None,
        };
        self.pace.has_failed((self.setup.now)(), asked);
        self.last = Last::Failed;
    }

    // ---- the download ------------------------------------------------------------

    fn download(&mut self, cx: &mut Context<Self>) {
        let offered = |found: &&Found| found.what == What::Available;
        let found = self.found.as_ref().filter(offered);
        let Some(release) = found.and_then(|found| found.release.clone()) else {
            return;
        };
        if self.is_at_work() {
            return;
        }
        self.leave_look();
        self.last = Last::Downloading { percent: 0 };
        self.tell(cx);
        let size = release.size().max(1);
        let (told, mut percent) = watch::channel(0_u8);
        let updates = self.updates.clone();
        let Some(work) = self.spawn(async move {
            let progress = move |bytes: u64| {
                let now = u8::try_from(bytes.min(size) * 100 / size).unwrap_or(100);
                told.send_if_modified(|before| std::mem::replace(before, now) != now);
            };
            // It ends with the app at the latest, and goes on from there.
            updates.download(&release, progress, pending()).await
        }) else {
            return;
        };
        self._work = Some(cx.spawn(async move |this, cx| {
            // It is dropped with the download.
            while percent.changed().await.is_ok() {
                let percent = *percent.borrow_and_update();
                let told = this.update(cx, |this, cx| {
                    this.last = Last::Downloading { percent };
                    this.tell(cx);
                });
                if told.is_err() {
                    return;
                }
            }
            let Ok(result) = work.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.downloaded(result, cx));
        }));
    }

    fn downloaded(&mut self, result: Result<Ready, Error>, cx: &mut Context<Self>) {
        match result {
            Ok(ready) => {
                self.last = Last::Nothing;
                self.is_ready(Some(ready), cx);
            }
            Err(e) => {
                self.has_failed("couldn't download the update", &e);
                // The next look offers it again. Until then only About says
                // something.
                self.found = None;
                self.tell(cx);
            }
        }
    }

    // ---- the restart -------------------------------------------------------------

    fn restart(&mut self, cx: &mut Context<Self>) {
        let is_at_work = self.is_at_work();
        let Some(found) = &mut self.found else {
            return;
        };
        if is_at_work || found.what != (What::Ready { is_busy: false }) {
            return;
        }
        found.what = What::Ready { is_busy: true };
        self.leave_look();
        // Also if that was a failure: this counts now.
        self.last = Last::Nothing;
        self.tell(cx);
        let (core, updates) = (self.setup.core.clone(), self.updates.clone());
        let running = self.setup.running.clone();
        let installer = self.setup.installer.clone();
        let work = async move {
            match exchange(&core, &updates, &*installer).await {
                Ok(()) => Ok(()),
                // What is there to install after that is another question.
                Err(why) => {
                    let why_not = running.can_be_replaced().err();
                    Err((why, ready_for(&updates, &running).await, why_not))
                }
            }
        };
        self.run(work, cx, |this, done, cx| match done {
            // The new version waits for the end of this one.
            Ok(()) => (this.setup.quit.clone())(cx),
            Err((why, ready, why_not)) => {
                this.last = Last::Nothing;
                match &mut this.found {
                    Some(found) if why_not.is_some() => found.what = What::ByHand,
                    _ => this.is_ready(ready, cx),
                }
                this.tell(cx);
                if let Some(sentence) = why.sentence() {
                    this.view.update(cx, |view, cx| view.complain(sentence, cx));
                }
            }
        });
    }

    // ---- what is shown -----------------------------------------------------------

    /// Tells both windows. Not from inside an update of one of them.
    fn tell(&self, cx: &mut Context<Self>) {
        settings_window::set_update(self.in_about(), cx);
        let newer = self.in_banner();
        self.view.update(cx, |view, cx| view.set_newer(newer, cx));
    }

    fn in_about(&self) -> Update {
        let version = || self.found.as_ref().map(|found| short(&found.version));
        let is_ready = |found: &Found| matches!(found.what, What::Ready { .. });
        let is_ready = self.found.as_ref().is_some_and(is_ready);
        match self.last {
            Last::Checking => Update::Checking,
            Last::Failed => Update::Failed {
                // It needs nobody's answer.
                ready: version().filter(|_| is_ready),
            },
            Last::UpToDate(at) => Update::UpToDate {
                checked: checked(at, (self.setup.now)()).into(),
            },
            Last::Downloading { percent } => Update::Downloading {
                version: version().unwrap_or_default(),
                percent,
            },
            Last::Nothing => match &self.found {
                None => Update::NotChecked,
                Some(found) => {
                    let version = short(&found.version);
                    match found.what {
                        What::Available => Update::Available { version },
                        What::ByHand => Update::ByHand { version },
                        What::Ready { is_busy } => Update::Ready { version, is_busy },
                    }
                }
            },
        }
    }

    fn in_banner(&self) -> Option<Newer> {
        if matches!(self.last, Last::Downloading { .. }) {
            return None;
        }
        let found = self.found.as_ref().filter(|found| found.in_banner)?;
        let is_closed = self.closed.iter().any(|(version, what)| {
            *version == found.version
                && std::mem::discriminant(what) == std::mem::discriminant(&found.what)
        });
        (!is_closed).then(|| Newer {
            version: short(&found.version),
            what: found.what,
            has_notes: found.notes.is_some(),
        })
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        // Dropped like anything else it would wait for a file that is read.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Found {
    fn new(news: News, what: What) -> Self {
        if !is_our_page(&news.notes) {
            warn!("the page about the update is not the project's, and is not offered");
        }
        Self {
            version: news.version,
            what,
            notes: Some(news.notes).filter(is_our_page),
            release: None,
            in_banner: true,
        }
    }
}

/// What can be installed now. An error is as good as nothing: a new download
/// puts that right, or says what is wrong.
async fn ready_for(updates: &Updates, running: &Running) -> Option<Ready> {
    let ready = updates.ready().await.unwrap_or_else(|e| {
        warn!("an update that was downloaded can't be used: {e}");
        None
    });
    ready.filter(|_| running.can_be_replaced().is_ok())
}

/// A version as the design writes it: `1.1`, and `1.1.2`.
fn short(version: &Version) -> SharedString {
    let text = version.to_string();
    let short = text
        .strip_suffix(".0")
        .filter(|_| !version.is_pre_release());
    short.unwrap_or(&text).to_owned().into()
}

const JUST_NOW: &str = "just now";

/// When the last look was, after "checked".
fn checked(at: SystemTime, now: SystemTime) -> String {
    let millis = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok());
    let (Some(millis), Some(today)) = (millis, Day::of(now)) else {
        return JUST_NOW.to_owned();
    };
    match format::when(millis, today) {
        Some(when) if Day::of(at) == Some(today) => format!("today {when}"),
        Some(when) if when == "Yesterday" => "yesterday".to_owned(),
        Some(when) => when,
        None => JUST_NOW.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_written_as_people_do() {
        for (version, written) in [
            ("1.1.0", "1.1"),
            ("1.1.2", "1.1.2"),
            ("2.0.0", "2.0"),
            ("1.10.0", "1.10"),
            ("1.1.0-beta.1", "1.1.0-beta.1"),
            ("1.1.0-beta.0", "1.1.0-beta.0"),
        ] {
            assert_eq!(short(&version.parse().unwrap()), written);
        }
    }

    #[test]
    fn a_look_was_today_or_on_a_day() {
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        // 4 October 2024, at midnight in Greenwich.
        let at = SystemTime::UNIX_EPOCH + 20_000 * DAY;
        let today = checked(at, at);
        let time = today.strip_prefix("today ").unwrap();
        assert!(time.len() == 5 && time.as_bytes()[2] == b':', "{time}");
        assert_eq!(checked(at, at + DAY), "yesterday");
        let day = checked(at, at + 9 * DAY);
        assert!(day.ends_with("Oct"), "{day}");
    }
}
