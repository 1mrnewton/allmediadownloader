//! All Media Downloader for the desktop.

// No console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assets;
mod browsers;
mod clipboard;
mod cookies;
mod crash;
mod details;
mod fonts;
mod format;
mod input;
mod instance;
mod log;
mod notices;
mod open_links;
mod paths;
mod quit;
mod refused;
mod settings;
mod settings_window;
mod sheet;
mod startup;
#[cfg(test)]
mod testing;
mod theme;
mod title_bar;
mod torrents;
mod tray;
mod ui;
mod updates;
mod view;

use std::{
    path::PathBuf,
    process::ExitCode,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use allmedia_core::{Core, CoreConfig, CoreHandle, LiveFixes, Settings};
use allmedia_ipc::{Endpoint, Link};
use allmedia_log::crash::Report;
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, Task, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, actions, point, px, size,
};
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::{error, info, warn};

use crate::{
    browsers::Browsers,
    cookies::Cookies,
    crash::Watch,
    instance::{Claimed, Place, WindowTask},
    open_links::{Opened, options},
    paths::Paths,
    quit::{LastSave, QUIT_WAIT, Signal},
    startup::{Cause, Failure},
    theme::{TRAFFIC_LIGHTS, ThemeChoice, WINDOW_DEFAULT, WINDOW_MIN},
    view::MainView,
};

actions!(allmedia, [Quit]);

pub(crate) const APP_NAME: &str = "All Media Downloader";
/// What a system knows the app by. The scripts in `packaging/` read it here.
#[cfg(not(target_os = "linux"))]
pub(crate) const APP_ID: &str = "io.github.1mrnewton.allmediadownloader";
#[cfg(target_os = "linux")]
pub(crate) const APP_ID: &str = LINUX_ID;
/// The same with a `_`: no part of a D-Bus name may begin with a digit, and
/// Apple allows no `_`. The `.desktop` file has this name.
#[cfg(target_os = "linux")]
const LINUX_ID: &str = "io.github._1mrnewton.allmediadownloader";
/// The project's page. Its issues are where problems go.
pub(crate) const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

/// How long a start waits for the download list. The app before this one
/// makes room for the next before it has saved, and saving takes at most
/// [`QUIT_WAIT`].
const LIST_WAIT: Duration = QUIT_WAIT.saturating_add(Duration::from_secs(1));

/// How long the first window waits for the settings, which say how it looks.
/// The core has them in memory by then and answers at once.
const SETTINGS_WAIT: Duration = Duration::from_secs(1);

fn main() -> ExitCode {
    // **Never take this out, and put nothing before it.** The version before
    // this one counts on it: it has started this process and is still running.
    // Without the wait the new version finds the old one at its place, hands
    // over to it and ends, and then there is none.
    allmedia_update::wait_for_old_version();
    let to_open = match options::read(std::env::args_os().skip(1)) {
        Ok(to_open) => to_open,
        Err(answer) => return answer.give(),
    };
    let paths = Paths::detect();
    let Some(start) = Start::new(&paths, instance::links(to_open)) else {
        return ExitCode::SUCCESS;
    };
    let app = Application::new().with_assets(assets::Assets);
    // A click on the icon in the Dock while there is no window.
    app.on_reopen(|cx| {
        cx.defer(|cx| {
            tray::show(cx);
        });
    });
    let opened = open_links::listen(&app);
    app.run(move |cx: &mut App| {
        cx.set_global(title_bar::SystemLook::new());
        cx.set_global(clipboard::Clipboard::of_system());
        start.open(opened, &paths, cx);
    });
    ExitCode::SUCCESS
}

/// A start of the app, before there is a window.
struct Start {
    log_file: Option<PathBuf>,
    /// `None` where another process is the app, or there is no folder for
    /// anything.
    watch: Option<Watch>,
    /// `None` where nothing is to be saved, or they can't be heard.
    signals: Option<UnboundedReceiver<Signal>>,
    app: Result<Started, Failure>,
}

impl Start {
    /// `None` if the app runs already and this process has nothing left to do.
    fn new(paths: &Paths, links: Vec<Link>) -> Option<Self> {
        // The log would be in this folder.
        let made = Endpoint::make_data_folder(&paths.data)
            .map_err(|e| Failure::new(Cause::DataFolder, paths.data.clone(), e));
        // Before the log, the crash reports and the download list, which
        // belong to the app that runs: another process may be that.
        let place = made.map(|()| instance::take_place(&paths.data, &links));
        let claimed = match place {
            Ok(Place::HandedOver) => return None,
            Ok(Place::Failed(failure)) | Err(failure) => {
                // Without a log. The window says it as well.
                eprintln!("{failure}");
                return Some(Self {
                    log_file: None,
                    watch: None,
                    signals: None,
                    app: Err(failure),
                });
            }
            Ok(Place::App(claimed)) => claimed,
        };
        let watch = Watch::begin(&paths.data);
        let log_file = log::start(&paths.data);
        info!(
            version = env!("CARGO_PKG_VERSION"),
            system = std::env::consts::OS,
            "app starting"
        );
        // Before there is anything to save. One that comes while the app
        // starts is heard once it has.
        let signals = quit::signals()
            .inspect_err(|e| warn!("a signal will end the app without a save: {e}"))
            .ok();
        let report = watch.look_back();
        let claimed = claimed
            .inspect_err(|e| warn!("other processes can't hand links to this one: {e}"))
            .ok();
        Some(Self {
            log_file,
            watch: Some(watch),
            signals,
            app: Started::new(claimed, links, report, paths),
        })
    }

    /// Opens the window: the main one, or the one that says why there is none.
    fn open(self, opened: Opened, paths: &Paths, cx: &mut App) {
        log::init(self.log_file, paths.data.clone(), cx);
        // Views read the theme from a global, so it exists before any
        // window does. Each window then sets it from its own appearance.
        let font = fonts::register(cx);
        let forced = ThemeChoice::from_env();
        settings_window::follow_look(&Settings::default(), forced, cx);
        cx.bind_keys([KeyBinding::new("secondary-q", Quit, None)]);
        let last_save = match self.app {
            Ok(started) => {
                let running = started.serve(paths);
                let last_save = running.last_save.clone();
                open_main(running, opened, paths, font, forced, cx);
                Some(last_save)
            }
            Err(failure) => {
                startup::open(failure, font, cx);
                None
            }
        };
        if let Some(signals) = self.signals {
            quit_on_signals(signals, last_save, cx);
        }
        // A start that failed was no crash, either. Last, so that the save on
        // the way out is still watched.
        if let Some(watch) = self.watch {
            watch.until_quit(cx);
        }
    }
}

/// The app without its window.
struct Started {
    core: CoreHandle,
    /// `None` if other processes can't reach this one.
    claimed: Option<Claimed>,
    /// What the app was started with.
    links: Vec<Link>,
    /// The crash before this start, which is to be offered.
    report: Option<Report>,
}

impl Started {
    fn new(
        claimed: Option<Claimed>,
        links: Vec<Link>,
        report: Option<Report>,
        paths: &Paths,
    ) -> Result<Self, Failure> {
        match start_core(paths) {
            Ok(core) => Ok(Self {
                core,
                claimed,
                links,
                report,
            }),
            Err(failure) => {
                if let Some(claimed) = claimed {
                    claimed.give_up();
                }
                Err(failure)
            }
        }
    }

    /// Begins to answer other processes. From here on there is something to
    /// save.
    fn serve(self, paths: &Paths) -> Running {
        let core = self.core;
        let served = self.claimed.map(|claimed| claimed.serve(core.clone()));
        let (reception, tasks) = served.unzip();
        let browsers = match &reception {
            Some(reception) => reception.browsers(),
            // Nobody can speak to this app, but it knows who did before.
            None => Browsers::of(&paths.data),
        };
        Running {
            last_save: Arc::new(LastSave::new(core.clone(), QUIT_WAIT).closing(reception)),
            core,
            browsers,
            tasks,
            links: self.links,
            report: self.report,
        }
    }
}

/// The app at work, still without its window.
struct Running {
    core: CoreHandle,
    /// Those whose extension has spoken to the app.
    browsers: Browsers,
    last_save: Arc<LastSave>,
    /// What other processes ask of the window.
    tasks: Option<UnboundedReceiver<WindowTask>>,
    links: Vec<Link>,
    report: Option<Report>,
}

/// Starts the core, once an app that is still saving has let go of the
/// download list.
fn start_core(paths: &Paths) -> Result<CoreHandle, Failure> {
    let until = Instant::now() + LIST_WAIT;
    loop {
        match Core::start(core_config(paths)) {
            Err(e) if e.is_in_use() && Instant::now() < until => {
                thread::sleep(Duration::from_millis(50));
            }
            started => {
                return started.map_err(|e| {
                    error!("can't start: {e}");
                    Failure::new(Cause::DownloadList, paths.data.clone(), e)
                });
            }
        }
    }
}

fn core_config(paths: &Paths) -> CoreConfig {
    let mut config = CoreConfig::new(&paths.downloads.system);
    config.save_to.clone_from(&paths.downloads.given);
    config.database = Some(paths.data.join("downloads.sqlite3"));
    config.live_fixes = LiveFixes::built_in(&paths.data);
    config
}

/// How the main window opens: at this place, or in the middle of the screen.
/// It opens again so after it was closed and the app went on ([`tray`]).
fn main_window(bounds: Option<WindowBounds>, cx: &App) -> WindowOptions {
    let (width, height) = WINDOW_DEFAULT;
    let (min_width, min_height) = WINDOW_MIN;
    let (lights_x, lights_y) = TRAFFIC_LIGHTS;
    let bounds = bounds.unwrap_or_else(|| {
        let middle = Bounds::centered(None, size(px(width), px(height)), cx);
        WindowBounds::Windowed(middle)
    });
    WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(min_width), px(min_height))),
        // On macOS the content runs under a transparent title bar and
        // the window buttons sit over the sidebar. Windows and Linux
        // keep the system title bar: a transparent one would take
        // the caption buttons away on Windows.
        titlebar: Some(TitlebarOptions {
            title: Some(APP_NAME.into()),
            appears_transparent: cfg!(target_os = "macos"),
            traffic_light_position: Some(point(px(lights_x), px(lights_y))),
        }),
        // Every surface is opaque, on every system.
        window_background: WindowBackgroundAppearance::Opaque,
        app_id: Some(APP_ID.into()),
        ..Default::default()
    }
}

/// Opens the main window, shows the icon in the tray, does what other
/// processes ask for, and opens the links the app was started with and those
/// that come later.
fn open_main(
    running: Running,
    opened: Opened,
    paths: &Paths,
    font: &'static str,
    forced: ThemeChoice,
    cx: &mut App,
) {
    input::bind_keys(cx);
    let Running {
        core,
        browsers,
        last_save,
        tasks,
        links,
        report,
    } = running;
    save_on_every_way_out(&last_save, cx);
    let now = quit::wait_for(core.settings(), SETTINGS_WAIT).and_then(Result::ok);
    let now = now.unwrap_or_else(|| {
        warn!("the settings couldn't be read before the window opened");
        Arc::default()
    });
    settings_window::follow_look(&now, forced, cx);

    // Both windows show them, and either can change them.
    let cookies = cx.new(|cx| Cookies::new(core.clone(), cx));
    let main = cx.open_window(main_window(None, cx), {
        let (core, cookies) = (core.clone(), cookies.clone());
        let downloads = paths.downloads.clone();
        move |window, cx| {
            settings_window::follow_appearance(window, cx);
            cx.new(|cx| MainView::new(core, font, downloads, cookies, window, cx))
        }
    });
    let kept = main.and_then(|window| {
        let last_save = last_save.clone();
        let setup = tray::Setup {
            data: paths.data.clone(),
            quit: Rc::new(move |cx| quit(last_save.clone(), cx)),
            reveal: Rc::new(|file, cx| cx.reveal_path(file)),
            minimise: Rc::new(|window| window.minimize_window()),
            system: tray::System::here(),
        };
        tray::begin(window, setup, cx)?;
        Ok((window, window.entity(cx)?))
    });
    let (window, view) = match kept {
        Ok(kept) => kept,
        Err(e) => {
            error!("can't open the window: {e:#}");
            cx.quit();
            return;
        }
    };
    let setup = settings_window::Setup {
        core: core.clone(),
        browsers: browsers::Setup::here(browsers),
        cookies,
        font,
        data: paths.data.clone(),
        downloads: paths.downloads.clone(),
        forced,
        pick_path: settings::system_picker(),
        open_path: Rc::new(|path, cx| cx.open_with_system(path)),
        try_folder: settings_window::try_folder(),
    };
    let is_automatic = now.check_updates;
    settings_window::begin(setup, now, view.clone(), cx);
    let for_update = last_save.clone();
    let for_update = updates::Setup::here(
        &paths.data,
        core.clone(),
        Rc::new(move |cx| quit(for_update.clone(), cx)),
    );
    updates::begin(for_update, is_automatic, &view, cx);
    tray::show_icon(cx);
    if let Some(system) = notices::OfSystem::here(cx) {
        let for_save = last_save.clone();
        let setup = notices::Setup {
            system: Rc::new(system),
            save: Rc::new(move |cx| save(for_save.clone(), cx)),
            quit: Rc::new(move |cx| quit(last_save.clone(), cx)),
        };
        notices::begin(setup, &view, cx);
    }
    cx.activate(true);
    if let Some(report) = report {
        let in_browser = Rc::new(|link: &str, cx: &mut App| cx.open_url(link));
        // It has just opened, and takes this.
        let _ = window.update(cx, |view, window, cx| {
            view.offer_report(report, in_browser, window, cx);
        });
    }
    if let Some(tasks) = tasks {
        do_for_others(tasks, cx);
    }
    open_links::serve(links, opened, core, cx);
}

/// Has the window do what comes of the requests of other processes. It comes
/// to the front whenever the user starts the app again, and opens for that if
/// it is closed.
fn do_for_others(mut tasks: UnboundedReceiver<WindowTask>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(task) = tasks.recv().await {
            match task {
                WindowTask::Show(answer) => {
                    let shown = cx.update(|cx| tray::show(cx).is_some());
                    // Without a window the app is ending. The answer is
                    // dropped, and the other process starts in its place.
                    if matches!(shown, Ok(true)) {
                        answer.accept();
                    }
                }
                WindowTask::TakeCookies { site, json, answer } => {
                    let _ = cx.update(|cx| tray::take_cookies(site, json, answer, cx));
                }
                WindowTask::Tell(refused) => {
                    let _ = cx.update(|cx| tray::tell_refused(&refused, cx));
                }
                WindowTask::Offer(links) => {
                    let _ = cx.update(|cx| tray::offer_links(&links, cx));
                }
            }
        }
    })
    .detach();
}

/// Makes the ways out of the app that are not a window's save first: our own
/// [`Quit`], and a quit that comes from the system (the Dock, logging out).
fn save_on_every_way_out(last_save: &Arc<LastSave>, cx: &mut App) {
    cx.on_action({
        let last_save = last_save.clone();
        move |_: &Quit, cx| quit(last_save.clone(), cx)
    });
    // A quit from the system never becomes our action: gpui calls this hook
    // and then gives the future it returns only 100 ms. The hook itself may
    // take its time, so the wait is here. The core runs on its own threads
    // and needs nothing from this one.
    let last_save = last_save.clone();
    cx.on_app_quit(move |cx| {
        settings_window::close(cx);
        last_save.run();
        info!("app stopped");
        async {}
    })
    .detach();
}

/// Leaves the app when a signal asks for it, as our own [`Quit`] does. Without
/// a last save there is nothing to lose.
fn quit_on_signals(
    mut signals: UnboundedReceiver<Signal>,
    last_save: Option<Arc<LastSave>>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        while let Some(signal) = signals.recv().await {
            info!(?signal, "asked to end");
            let last_save = last_save.clone();
            let _ = cx.update(|cx| match last_save {
                Some(last_save) => quit(last_save, cx),
                None => cx.quit(),
            });
        }
    })
    .detach();
}

/// Pauses and saves every download, then exits.
fn quit(last_save: Arc<LastSave>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let saved = cx.update(|cx| {
            notices::quits(cx);
            save(last_save, cx)
        });
        if let Ok(saved) = saved {
            saved.await;
            let _ = cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

/// Pauses and saves every download, and stops the core: see [`LastSave::run`].
/// Says whether everything is saved ([`LastSave::saves_everything`]). The wait
/// is on another thread, so the window stays alive meanwhile.
fn save(last_save: Arc<LastSave>, cx: &mut App) -> Task<bool> {
    // Later, for the way out may begin inside of the window that is to be
    // closed. After that the core has what was typed there.
    cx.spawn(async move |cx| {
        if cx.update(settings_window::close).is_err() {
            return false;
        }
        cx.background_spawn(async move { last_save.saves_everything() })
            .await
    })
}

#[cfg(test)]
mod tests {
    use allmedia_core::{LiveSources, PublicKey};
    use allmedia_testkit::{ServerConfig, serve};
    use tokio::runtime::Runtime;

    use super::*;
    use crate::{
        quit::wait_for,
        testing::{Folders, PATIENCE, wait_until},
    };

    /// In the text, for nothing that runs could tell it: where there is no
    /// version before, it does nothing.
    #[test]
    fn the_first_thing_is_to_wait_for_the_version_before() {
        let text = include_str!("main.rs");
        let (_, main) = text.split_once("\nfn main() -> ExitCode {\n").unwrap();
        let mut lines = main.lines().map(str::trim);
        let first = lines.find(|line| !line.is_empty() && !line.starts_with("//"));
        assert_eq!(first, Some("allmedia_update::wait_for_old_version();"));
    }

    /// The whole difference between the app now and with a key and an address
    /// built in.
    #[test]
    fn live_fixes_are_fetched_as_soon_as_there_is_a_key() {
        const FILES: [&str; 2] = ["/patches.signed", "/scripts.signed"];
        // The public key of the first test in RFC 8032: nobody's.
        let key: PublicKey = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        let server_runtime = Runtime::new().unwrap();
        let server = server_runtime.block_on(serve(ServerConfig::new(1)));
        let sources = || LiveSources {
            patches: Some(server.url_for(FILES[0])),
            scripts: Some(server.url_for(FILES[1])),
        };
        let asked = || FILES.map(|file| server.state.requests_to(file).len());
        let folders = Folders::new("live");
        let paths = folders.0.paths();
        let stop = |core: &CoreHandle| {
            wait_for(core.shutdown(), PATIENCE).unwrap().unwrap();
        };

        let folder = paths.data.join("live-fixes");
        for keys in [None, Some(Vec::new())] {
            let start = || start_core(&paths).unwrap();
            let core = match keys {
                Some(keys) => LiveFixes::with_stand_in(keys, sources(), start),
                None => start(),
            };
            wait_for(core.inspect(server.url().as_str()), PATIENCE)
                .unwrap()
                .unwrap();
            stop(&core);
            assert_eq!(asked(), [0, 0], "there is no key");
            assert!(!folder.exists());
        }

        let config = LiveFixes::with_stand_in(vec![key], sources(), || core_config(&paths));
        let live = config.live_fixes.expect("it is switched on");
        assert_eq!(live.folder, folder);
        let core = LiveFixes::with_stand_in(vec![key], sources(), || start_core(&paths).unwrap());
        wait_until("both looks", || core.live_fixes().looked_at.is_some());
        stop(&core);
        assert_eq!(asked(), [1, 1]);
        assert!(folder.is_dir());
    }
}
