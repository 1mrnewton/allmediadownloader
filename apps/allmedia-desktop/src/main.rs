//! All Media Downloader for the desktop.

// No console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assets;
mod fonts;
mod format;
mod input;
mod log;
mod paths;
mod theme;
mod ui;
mod view;

use allmedia_core::{AddRequest, Core, CoreConfig, CoreHandle};
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, actions, point, px, size,
};

use crate::{
    theme::{TRAFFIC_LIGHTS, Theme, ThemeChoice, WINDOW_DEFAULT, WINDOW_MIN},
    view::MainView,
};

actions!(allmedia, [Quit]);

fn main() {
    let paths = paths::Paths::detect();
    if let Err(e) = std::fs::create_dir_all(&paths.data) {
        eprintln!("can't create {}: {e}", paths.data.display());
        std::process::exit(1);
    }
    let folder = paths::shown(&paths.downloads);
    let mut config = CoreConfig::new(&paths.downloads);
    config.database = Some(paths.data.join("downloads.sqlite3"));
    let core = match Core::start(config) {
        Ok(core) => core,
        Err(e) => {
            eprintln!("can't start: {e}");
            std::process::exit(1);
        }
    };

    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            input::bind_keys(cx);
            log::init(cx);
            // Views read the theme from a global, so it exists before any
            // window does. Each window then sets it from its own appearance.
            let font = fonts::register(cx);
            let choice = ThemeChoice::from_env();
            cx.set_global(choice.theme(cx.window_appearance()));
            cx.bind_keys([KeyBinding::new("secondary-q", Quit, None)]);
            cx.on_action({
                let core = core.clone();
                move |_: &Quit, cx| quit(core.clone(), cx)
            });

            // Quit from the Dock or the app menu skips our Quit action, and gpui
            // waits only ~100 ms here. Best effort; periodic saves cover the rest.
            cx.on_app_quit({
                let core = core.clone();
                move |_| {
                    let core = core.clone();
                    async move {
                        let _ = core.shutdown().await;
                    }
                }
            })
            .detach();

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
                    title: Some("All Media Downloader".into()),
                    appears_transparent: cfg!(target_os = "macos"),
                    traffic_light_position: Some(point(px(lights_x), px(lights_y))),
                }),
                // Every surface is opaque, on every system.
                window_background: WindowBackgroundAppearance::Opaque,
                app_id: Some("io.github.1mrnewton.allmediadownloader".into()),
                ..Default::default()
            };
            let opened = cx.open_window(options, {
                let core = core.clone();
                let folder = folder.clone();
                move |window, cx| {
                    follow_appearance(choice, window, cx);
                    // Closing the main window quits, after saving.
                    let on_close = core.clone();
                    window.on_window_should_close(cx, move |_, cx| {
                        quit(on_close.clone(), cx);
                        false
                    });
                    cx.new(|cx| MainView::new(core, font, folder, window, cx))
                }
            });
            if let Err(e) = opened {
                eprintln!("can't open the window: {e}");
                cx.quit();
                return;
            }
            cx.activate(true);

            // Links passed on the command line (or by "Open with") are added.
            let links: Vec<String> = std::env::args().skip(1).collect();
            if !links.is_empty() {
                let core = core.clone();
                cx.spawn(async move |_| {
                    for link in links {
                        if let Err(e) = core.add(AddRequest::new(&link)).await {
                            eprintln!("{link}: {e}");
                        }
                    }
                })
                .detach();
            }
        });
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

/// Pauses and saves every download, then exits. gpui only waits ~100 ms for
/// quit hooks, so we finish the core's shutdown before asking it to quit.
fn quit(core: CoreHandle, cx: &mut App) {
    cx.spawn(async move |cx| {
        let _ = core.shutdown().await;
        let _ = cx.update(|cx| cx.quit());
    })
    .detach();
}
