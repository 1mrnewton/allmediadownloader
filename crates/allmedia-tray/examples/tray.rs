//! The tray beside a gpui window. Shows the icon in its forms, prints the
//! menu as the system has it and every event, and ends by itself after some
//! seconds.
//!
//! On macOS it also looks at the application's own menu bar and its delegate
//! before the tray is made and after it is gone, and fails if they are not the
//! same.
//!
//! `cargo run -p allmedia-tray --example tray`

use std::time::Duration;

use allmedia_tray::{Panel, Recent, Tray, TrayState};
use gpui::{
    App, Application, AsyncApp, Bounds, Context, Menu, MenuItem, Render, Window, WindowBounds,
    WindowOptions, actions, div, prelude::*, px, rgb, size,
};

actions!(tray_example, [Leave]);

/// How long each state is shown.
const STAGE: Duration = Duration::from_millis(1500);

struct Note;

impl Render for Note {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let note = "The icon is in the menu bar. This closes by itself.";
        div()
            .size_full()
            .p(px(20.))
            .bg(rgb(0xFBFAF8))
            .text_size(px(13.))
            .child(note)
    }
}

fn main() {
    Application::new().run(|cx: &mut App| {
        cx.on_action(|_: &Leave, cx| cx.quit());
        cx.set_menus(vec![Menu {
            name: "Tray example".into(),
            items: vec![MenuItem::action("Quit", Leave)],
        }]);
        let bounds = Bounds::centered(None, size(px(340.), px(80.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // It must not take the keyboard from what the user is doing.
            focus: false,
            ..WindowOptions::default()
        };
        if let Err(why) = cx.open_window(options, |_, cx| cx.new(|_| Note)) {
            eprintln!("no window: {why}");
            std::process::exit(1);
        }

        let before = application::now();
        println!("before: {before}");
        let state = TrayState::default();
        let (tray, mut events) = match Tray::new(&state, Panel::default()) {
            Ok(made) => made,
            Err(why) => {
                eprintln!("no tray: {why}");
                std::process::exit(1);
            }
        };
        println!("made: {tray:#?}");
        println!(
            "a second one: {:?}",
            Tray::new(&state, Panel::default()).map(drop)
        );

        cx.spawn(async move |_| {
            while let Some(event) = events.next().await {
                println!("event: {event:?}");
            }
            println!("events: ended");
        })
        .detach();
        cx.spawn(async move |cx: &mut AsyncApp| {
            show(tray, cx).await;
            let after = application::now();
            println!("after: {after}");
            if after != before {
                eprintln!("the application's own menu bar or delegate is another one now");
                std::process::exit(1);
            }
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    });
}

/// Goes through the states, as the app would: `set`, then `flush` when told.
async fn show(mut tray: Tray, cx: &mut AsyncApp) {
    let running = TrayState {
        downloading: 2,
        speed: 5_641_339,
        limit: Some(10 * 1024 * 1024),
        ..TrayState::default()
    };
    let file = |id: &str, name: &str| Recent {
        id: id.to_owned(),
        name: name.to_owned(),
    };
    let finished = TrayState {
        downloading: 1,
        speed: 317_440,
        needs_attention: true,
        recent: vec![
            file("2", "Salt & Pepper_live.mp4"),
            file(
                "1",
                "holiday\u{202E}gpj.a very long name that nobody wants to read whole.exe",
            ),
        ],
        ..running.clone()
    };
    let paused = TrayState {
        downloading: 0,
        paused_all: true,
        needs_attention: false,
        limit: None,
        ..finished.clone()
    };
    for (what, state) in [
        ("two running", running),
        ("one finished, one failed", finished),
        ("paused", paused),
    ] {
        cx.background_executor().timer(STAGE).await;
        let mut wait = tray.set(&state);
        while let Some(time) = wait {
            cx.background_executor().timer(time).await;
            wait = tray.flush();
        }
        println!("{what}: {tray:#?}");
    }
    cx.background_executor().timer(STAGE).await;
}

/// The application object that gpui made, looked at from outside.
#[cfg(target_os = "macos")]
mod application {
    use objc2::MainThreadMarker;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::NSApplication;

    pub(crate) fn now() -> String {
        let main = MainThreadMarker::new().expect("on the main thread");
        let app = NSApplication::sharedApplication(main);
        let menu = app.mainMenu().map(|menu| {
            let titles: Vec<String> = menu
                .itemArray()
                .iter()
                .map(|item| item.title().to_string())
                .collect();
            format!("{:p} {titles:?}", &*menu)
        });
        let delegate = app.delegate().map(|delegate| {
            let object: &AnyObject = delegate.as_ref();
            format!("{:p} {}", object, object.class())
        });
        let class = AnyObject::class(app.as_ref());
        format!("application {class}, menu bar {menu:?}, delegate {delegate:?}")
    }
}

#[cfg(not(target_os = "macos"))]
mod application {
    pub(crate) fn now() -> &'static str {
        "no menu bar of the application's on this system"
    }
}
