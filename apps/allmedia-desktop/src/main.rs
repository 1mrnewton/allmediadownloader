//! All Media Downloader for the desktop.

// No console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod format;
mod input;
mod paths;
mod theme;
mod view;

use allmedia_core::{AddRequest, Core, CoreConfig, CoreHandle};
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions,
    actions, px, size,
};

use crate::view::MainView;

actions!(allmedia, [Quit]);

fn main() {
    let paths = paths::Paths::detect();
    if let Err(e) = std::fs::create_dir_all(&paths.data) {
        eprintln!("can't create {}: {e}", paths.data.display());
        std::process::exit(1);
    }
    let mut config = CoreConfig::new(&paths.downloads);
    config.database = Some(paths.data.join("downloads.sqlite3"));
    let core = match Core::start(config) {
        Ok(core) => core,
        Err(e) => {
            eprintln!("can't start: {e}");
            std::process::exit(1);
        }
    };

    Application::new().run(move |cx: &mut App| {
        input::bind_keys(cx);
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

        let bounds = Bounds::centered(None, size(px(1000.), px(620.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(720.), px(360.))),
            titlebar: Some(TitlebarOptions {
                title: Some("All Media Downloader".into()),
                ..Default::default()
            }),
            app_id: Some("io.github.1mrnewton.allmediadownloader".into()),
            ..Default::default()
        };
        let opened = cx.open_window(options, {
            let core = core.clone();
            move |window, cx| {
                // Closing the main window quits, after saving.
                let on_close = core.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    quit(on_close.clone(), cx);
                    false
                });
                cx.new(|cx| MainView::new(core, window, cx))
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

/// Pauses and saves every download, then exits. gpui only waits ~100 ms for
/// quit hooks, so we finish the core's shutdown before asking it to quit.
fn quit(core: CoreHandle, cx: &mut App) {
    cx.spawn(async move |cx| {
        let _ = core.shutdown().await;
        let _ = cx.update(|cx| cx.quit());
    })
    .detach();
}
