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
mod ui;
mod view;

use std::{
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use allmedia_core::{Core, CoreConfig, CoreHandle, LiveFixes, Settings};
use allmedia_ipc::{Endpoint, Link};
use allmedia_log::crash::Report;
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowOptions, actions, point, px, size,
};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use crate::{
    browsers::Browsers,
    cookies::Cookies,
    crash::Watch,
    instance::{Claimed, Place, WindowTask},
    paths::Paths,
    quit::{LastSave, QUIT_WAIT},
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

fn main() {
    let paths = Paths::detect();
    let links = instance::links(std::env::args_os().skip(1));
    let Some(start) = Start::new(&paths, links) else {
        return;
    };
    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            cx.set_global(title_bar::SystemLook::new());
            cx.set_global(clipboard::Clipboard::of_system());
            start.open(&paths, cx);
        });
}

/// A start of the app, before there is a window.
struct Start {
    log_file: Option<PathBuf>,
    /// `None` where another process is the app, or there is no folder for
    /// anything.
    watch: Option<Watch>,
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
        let report = watch.look_back();
        let claimed = claimed
            .inspect_err(|e| warn!("other processes can't hand links to this one: {e}"))
            .ok();
        Some(Self {
            log_file,
            watch: Some(watch),
            app: Started::new(claimed, links, report, paths),
        })
    }

    /// Opens the window: the main one, or the one that says why there is none.
    fn open(self, paths: &Paths, cx: &mut App) {
        log::init(self.log_file, paths.data.clone(), cx);
        // Views read the theme from a global, so it exists before any
        // window does. Each window then sets it from its own appearance.
        let font = fonts::register(cx);
        let forced = ThemeChoice::from_env();
        settings_window::follow_look(&Settings::default(), forced, cx);
        cx.bind_keys([KeyBinding::new("secondary-q", Quit, None)]);
        match self.app {
            Ok(started) => open_main(started, paths, font, forced, cx),
            Err(failure) => startup::open(failure, font, cx),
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

/// Opens the main window, adds the links the app was started with, and
/// begins to serve other processes.
fn open_main(
    started: Started,
    paths: &Paths,
    font: &'static str,
    forced: ThemeChoice,
    cx: &mut App,
) {
    input::bind_keys(cx);
    let Started {
        core,
        claimed,
        links,
        report,
    } = started;
    let (reception, tasks) = claimed.map(|claimed| claimed.serve(core.clone())).unzip();
    let browsers = match &reception {
        Some(reception) => reception.browsers(),
        // Nobody can speak to this app, but it knows who did before.
        None => Browsers::of(&paths.data),
    };
    let last_save = Arc::new(LastSave::new(core.clone(), QUIT_WAIT).closing(reception));
    save_on_every_way_out(&last_save, cx);
    let now = quit::wait_for(core.settings(), SETTINGS_WAIT).and_then(Result::ok);
    let now = now.unwrap_or_else(|| {
        warn!("the settings couldn't be read before the window opened");
        Arc::default()
    });
    settings_window::follow_look(&now, forced, cx);

    let (width, height) = WINDOW_DEFAULT;
    let (min_width, min_height) = WINDOW_MIN;
    let (lights_x, lights_y) = TRAFFIC_LIGHTS;
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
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
    };
    // Both windows show them, and either can change them.
    let cookies = cx.new(|cx| Cookies::new(core.clone(), cx));
    let opened = cx.open_window(options, {
        let (core, cookies) = (core.clone(), cookies.clone());
        let downloads = paths.downloads.clone();
        move |window, cx| {
            settings_window::follow_appearance(window, cx);
            // Closing the main window quits, after saving.
            window.on_window_should_close(cx, move |_, cx| {
                quit(last_save.clone(), cx);
                false
            });
            cx.new(|cx| MainView::new(core, font, downloads, cookies, window, cx))
        }
    });
    let window = match opened {
        Ok(window) => window,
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
    settings_window::begin(setup, now, window, cx);
    cx.activate(true);
    if let Some(report) = report {
        let in_browser = Rc::new(|link: &str, cx: &mut App| cx.open_url(link));
        // It has just opened, and takes this.
        let _ = window.update(cx, |view, window, cx| {
            view.offer_report(report, in_browser, window, cx);
        });
    }
    if let Some(tasks) = tasks {
        do_for_others(window, tasks, cx);
    }

    // Links passed on the command line (or by "Open with") are added.
    if !links.is_empty() {
        cx.spawn(async move |cx| {
            if let Some(refused) = instance::add_each(&core, links).await {
                // Without the window there is nobody to tell.
                let _ = window.update(cx, |view, _, cx| {
                    view.opened_links_refused(&refused, cx);
                });
            }
        })
        .detach();
    }
}

/// Has the window do what comes of the requests of other processes. It comes
/// to the front whenever the user starts the app again.
fn do_for_others(
    window: WindowHandle<MainView>,
    mut tasks: mpsc::UnboundedReceiver<WindowTask>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        while let Some(task) = tasks.recv().await {
            match task {
                WindowTask::Show(answer) => {
                    let shown = cx.update(|cx| {
                        cx.activate(true);
                        window.update(cx, |_, window, _| window.activate_window())
                    });
                    // Without a window the app is ending. The answer is
                    // dropped, and the other process starts in its place.
                    if matches!(shown, Ok(Ok(()))) {
                        answer.accept();
                    }
                }
                WindowTask::TakeCookies { site, json, answer } => {
                    let mut answer = Some(answer);
                    let _ = window.update(cx, |view, window, cx| {
                        if let Some(answer) = answer.take() {
                            view.take_cookies(site, json, answer, window, cx);
                        }
                    });
                    if let Some(answer) = answer {
                        answer.refuse_with(cookies::words::NO_WINDOW);
                    }
                }
                WindowTask::Tell(refused) => {
                    let _ = window.update(cx, |view, _, cx| {
                        view.opened_links_refused(&refused, cx);
                    });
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

/// Pauses and saves every download, then exits. The wait is on another
/// thread, so the window stays alive while the core stops.
fn quit(last_save: Arc<LastSave>, cx: &mut App) {
    // The way out may begin inside of the window that is to be closed.
    cx.defer(move |cx| {
        settings_window::close(cx);
        // By then the core has what was typed there.
        cx.defer(move |cx| {
            let stopped = cx
                .background_executor()
                .spawn(async move { last_save.run() });
            cx.spawn(async move |cx| {
                stopped.await;
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        });
    });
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
