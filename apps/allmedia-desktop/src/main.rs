//! All Media Downloader for the desktop.

// No console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assets;
mod details;
mod fonts;
mod format;
mod input;
mod instance;
mod log;
mod paths;
mod quit;
mod settings;
mod sheet;
mod startup;
#[cfg(test)]
mod testing;
mod theme;
mod ui;
mod view;

use std::{fs, sync::Arc};

use allmedia_core::{AddRequest, Core, CoreConfig, CoreHandle};
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, actions, point, px, size,
};
use tracing::{error, info, warn};

use crate::{
    paths::Paths,
    quit::{LastSave, QUIT_WAIT},
    startup::{Cause, Failure},
    theme::{TRAFFIC_LIGHTS, Theme, ThemeChoice, WINDOW_DEFAULT, WINDOW_MIN},
    view::MainView,
};

actions!(allmedia, [Quit]);

pub(crate) const APP_NAME: &str = "All Media Downloader";
pub(crate) const APP_ID: &str = "io.github.1mrnewton.allmediadownloader";

fn main() {
    let paths = Paths::detect();
    let made = fs::create_dir_all(&paths.data);
    let log_file = match &made {
        Ok(()) => log::start(&paths.data),
        Err(e) => {
            // The log would be in this folder. The window says it as well.
            eprintln!("can't create {}: {e}", paths.data.display());
            None
        }
    };
    info!(
        version = env!("CARGO_PKG_VERSION"),
        system = std::env::consts::OS,
        "app starting"
    );
    let core = made
        .map_err(|e| Failure::new(Cause::DataFolder, paths.data.clone(), e))
        .and_then(|()| start_core(&paths));

    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            log::init(log_file, paths.data.clone(), cx);
            // Views read the theme from a global, so it exists before any
            // window does. Each window then sets it from its own appearance.
            let font = fonts::register(cx);
            let choice = ThemeChoice::from_env();
            cx.set_global(choice.theme(cx.window_appearance()));
            cx.bind_keys([KeyBinding::new("secondary-q", Quit, None)]);
            match core {
                Ok(core) => open_main(core, &paths, font, choice, cx),
                Err(failure) => startup::open(failure, font, choice, cx),
            }
        });
}

fn start_core(paths: &Paths) -> Result<CoreHandle, Failure> {
    let mut config = CoreConfig::new(&paths.downloads);
    config.database = Some(paths.data.join("downloads.sqlite3"));
    Core::start(config).map_err(|e| {
        error!("can't start: {e}");
        Failure::new(Cause::DownloadList, paths.data.clone(), e)
    })
}

/// Opens the main window and adds the links the app was started with.
fn open_main(
    core: CoreHandle,
    paths: &Paths,
    font: &'static str,
    choice: ThemeChoice,
    cx: &mut App,
) {
    input::bind_keys(cx);
    let last_save = Arc::new(LastSave::new(core.clone(), QUIT_WAIT));
    save_on_every_way_out(&last_save, cx);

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
    let opened = cx.open_window(options, {
        let core = core.clone();
        let folder = paths.downloads.clone();
        move |window, cx| {
            follow_appearance(choice, window, cx);
            // Closing the main window quits, after saving.
            window.on_window_should_close(cx, move |_, cx| {
                quit(last_save.clone(), cx);
                false
            });
            cx.new(|cx| MainView::new(core, font, folder, window, cx))
        }
    });
    let main = match opened {
        Ok(main) => main,
        Err(e) => {
            error!("can't open the window: {e:#}");
            cx.quit();
            return;
        }
    };
    cx.activate(true);

    // Links passed on the command line (or by "Open with") are added.
    let links: Vec<String> = std::env::args().skip(1).collect();
    if !links.is_empty() {
        cx.spawn(async move |cx| {
            for link in links {
                if let Err(e) = core.add(AddRequest::new(&link)).await {
                    let why = log::refusal(&link, &e);
                    let link = allmedia_log::bare_link(&link);
                    warn!(link, "link from the command line refused: {why}");
                    let _ = main.update(cx, |view, _, cx| view.opened_link_refused(&e, cx));
                }
            }
        })
        .detach();
    }
}

/// Sets the theme from the window's appearance, now and whenever the system
/// switches between light and dark. Replacing the global and redrawing the
/// window re-themes every surface in one frame.
fn follow_appearance(choice: ThemeChoice, window: &mut Window, cx: &mut App) {
    cx.set_global::<Theme>(choice.theme(window.appearance()));
    window
        .observe_window_appearance(move |window, cx| {
            cx.set_global::<Theme>(choice.theme(window.appearance()));
            window.refresh();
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
    cx.on_app_quit(move |_| {
        last_save.run();
        info!("app stopped");
        async {}
    })
    .detach();
}

/// Pauses and saves every download, then exits. The wait is on another
/// thread, so the window stays alive while the core stops.
fn quit(last_save: Arc<LastSave>, cx: &mut App) {
    let stopped = cx
        .background_executor()
        .spawn(async move { last_save.run() });
    cx.spawn(async move |cx| {
        stopped.await;
        let _ = cx.update(|cx| cx.quit());
    })
    .detach();
}
