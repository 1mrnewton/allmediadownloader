//! The dialog about a crash with made-up reports, for looking at every kind of
//! them.
//!
//! `cargo run -p allmedia-desktop --example crash_dialog` lists the reports; a
//! press opens one. After `--` the first word is the report to open at once and
//! the rest are keys, so that it can be looked at without a hand on the
//! keyboard: `-- long tab end`.
//!
//! Each report is a file for as long as it takes to read it, in a folder of its
//! own among the temporary ones. No browser opens: the link that would is
//! printed.
//!
//! `ALLMEDIA_THEME=dark` or `light` sets the theme. `ALLMEDIA_WINDOW=min`
//! opens the smallest window the app can have.

use std::{fs, io, path::Path, process, rc::Rc, time::Duration};

use allmedia_log::crash::{Report, unseen};
use gpui::{
    App, AppContext, Application, Bounds, Context, DismissEvent, Entity, FocusHandle, Keystroke,
    Render, SharedString, Subscription, Window, WindowBounds, WindowHandle, WindowOptions, div,
    prelude::*, px, size,
};

#[path = "../src/assets.rs"]
mod assets;
#[allow(dead_code)] // The app alone watches for crashes.
#[path = "../src/crash/mod.rs"]
mod crash;
#[path = "../src/fonts.rs"]
mod fonts;
#[allow(dead_code)]
#[path = "../src/format.rs"]
mod format;
#[allow(dead_code)] // For the fields in `ui`, which the dialog has none of.
#[path = "../src/input.rs"]
mod input;
#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;
#[path = "crash_dialog/samples.rs"]
mod samples;
/// What the dialog shares with those of the settings.
mod settings {
    #[path = "../../src/settings/overlay.rs"]
    pub(crate) mod overlay;
}
#[allow(dead_code)]
#[path = "../src/theme.rs"]
mod theme;
// The example draws with less of these than the window does.
#[allow(dead_code, unused_imports)]
#[path = "../src/ui/mod.rs"]
mod ui;

use crash::{CrashDialog, CrashEvent};
use samples::{SAMPLES, Sample};
use theme::{
    FeaturesExt, SP_8, SP_16, SP_24, TEXT_MD, TEXT_SM_STRONG, TextExt, Theme, ThemeChoice,
    WINDOW_DEFAULT, WINDOW_MIN, features_ui,
};
use ui::{Button, keyboard_root};

const APP_NAME: &str = "All Media Downloader";
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

/// Between two keys that were given on the command line.
const KEY_PAUSE: Duration = Duration::from_millis(120);

/// The report as the app would find it at its next start.
fn found(text: &str) -> io::Result<Option<Report>> {
    let output = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target");
    let folder = Path::new(output).join(format!("crash-dialog-{}", process::id()));
    fs::create_dir_all(&folder)?;
    let read = || {
        fs::write(folder.join("crash-20261225T095519123Z-1-1-new.txt"), text)?;
        Ok(unseen(&folder).pop())
    };
    let report = read();
    fs::remove_dir_all(&folder)?;
    report
}

struct Gallery {
    focus: FocusHandle,
    font: &'static str,
    /// The last thing that happened.
    last: SharedString,
    theme: ThemeChoice,
    dialog: Option<(Entity<CrashDialog>, [Subscription; 2])>,
}

impl Gallery {
    fn new(font: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_appearance(window, |this, window, cx| {
            cx.set_global(this.theme.theme(window.appearance()));
            window.refresh();
        })
        .detach();
        let theme = ThemeChoice::from_env();
        cx.set_global(theme.theme(window.appearance()));
        let focus = cx.focus_handle();
        window.focus(&focus);
        Self {
            focus,
            font,
            last: "Nothing done yet".into(),
            theme,
            dialog: None,
        }
    }

    fn say(&mut self, what: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.last = what.into();
        println!("{}", self.last);
        cx.notify();
    }

    fn open(&mut self, sample: &'static Sample, window: &mut Window, cx: &mut Context<Self>) {
        let report = match found(&(sample.text)()) {
            Ok(Some(report)) => report,
            Ok(None) => return self.say("This is no report", cx),
            Err(e) => return self.say(format!("Can't write the report: {e}"), cx),
        };
        let open_link = Rc::new(|link: &str, _: &mut App| {
            println!("a link of {} characters: {link}", link.len());
        });
        // It has no file any more, which counts as marked.
        let Some(dialog) = crash::offer(report, open_link, window, cx) else {
            return self.say("The report can't be marked as seen", cx);
        };
        let events = [
            cx.subscribe(&dialog, |this, _, event: &CrashEvent, cx| {
                this.say(format!("{event:?}"), cx);
            }),
            cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
                this.dialog = None;
                this.say("Closed", cx);
            }),
        ];
        self.dialog = Some((dialog, events));
        cx.notify();
    }
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let samples = SAMPLES.iter().map(|sample| {
            Button::new(sample.name, sample.name)
                .on_press(cx.listener(move |this, _, window, cx| this.open(sample, window, cx)))
        });
        keyboard_root(div(), &self.focus)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .gap(px(SP_16))
            .p(px(SP_24))
            .bg(t.bg_sheet)
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .font_family(self.font)
            .features(features_ui())
            .child(div().text(TEXT_SM_STRONG).child("Crash report"))
            .child(div().flex().flex_wrap().gap(px(SP_8)).children(samples))
            .child(div().text_color(t.text_secondary).child(self.last.clone()))
            .children(self.dialog.as_ref().map(|(dialog, _)| dialog.clone()))
    }
}

/// Opens the report that was asked for and presses the keys.
fn drive(window: WindowHandle<Gallery>, cx: &mut App) {
    let mut words = std::env::args().skip(1);
    let Some(name) = words.next() else {
        return;
    };
    let Some(sample) = SAMPLES.iter().find(|sample| sample.name == name) else {
        eprintln!("no such report: {name}");
        return;
    };
    let keys: Vec<Keystroke> = words
        .filter_map(|word| {
            Keystroke::parse(&word)
                .inspect_err(|e| eprintln!("no such key: {e}"))
                .ok()
        })
        .collect();
    cx.spawn(async move |cx| {
        let opened = window.update(cx, |gallery, window, cx| gallery.open(sample, window, cx));
        if opened.is_err() {
            return;
        }
        for key in keys {
            cx.background_executor().timer(KEY_PAUSE).await;
            let _ = cx.update_window(window.into(), |_, window, cx| {
                window.dispatch_keystroke(key, cx);
            });
        }
    })
    .detach();
}

fn main() {
    Application::new()
        .with_assets(assets::Assets)
        .run(|cx: &mut App| {
            cx.on_window_closed(|cx| cx.quit()).detach();
            let font = fonts::register(cx);
            let smallest = std::env::var("ALLMEDIA_WINDOW").is_ok_and(|size| size == "min");
            let (width, height) = if smallest { WINDOW_MIN } else { WINDOW_DEFAULT };
            let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            match cx.open_window(options, |window, cx| {
                cx.new(|cx| Gallery::new(font, window, cx))
            }) {
                Ok(window) => {
                    cx.activate(true);
                    drive(window, cx);
                }
                Err(e) => {
                    eprintln!("can't open the window: {e}");
                    cx.quit();
                }
            }
        });
}
