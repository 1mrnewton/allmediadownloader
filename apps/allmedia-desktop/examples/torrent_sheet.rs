//! The torrent sheet with made-up torrents, for looking at every state of it.
//!
//! `cargo run -p allmedia-desktop --example torrent_sheet` lists the states;
//! a press opens one. After `--` the first word is the state to open at once
//! and the rest are keys, so that a state can be looked at without a hand on
//! the keyboard: `-- drawing down space`.
//!
//! `ALLMEDIA_THEME=dark` or `light` sets the theme. `ALLMEDIA_WINDOW=min`
//! opens the smallest window the app can have.

use std::{path::PathBuf, time::Duration};

use gpui::{
    App, AppContext, Application, Bounds, Context, DismissEvent, Entity, FocusHandle, Keystroke,
    Render, SharedString, Subscription, Window, WindowBounds, WindowHandle, WindowOptions, div,
    prelude::*, px, size,
};

#[path = "../src/assets.rs"]
mod assets;
#[path = "../src/fonts.rs"]
mod fonts;
#[allow(dead_code)]
#[path = "../src/format.rs"]
mod format;
#[allow(dead_code)] // For the fields in `ui`, which the sheet has none of.
#[path = "../src/input.rs"]
mod input;
#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;
#[path = "torrent_sheet/samples.rs"]
mod samples;
#[allow(dead_code)]
#[path = "../src/theme.rs"]
mod theme;
#[allow(dead_code, unused_imports)] // The window uses more of it.
#[path = "../src/torrents/mod.rs"]
mod torrents;
// The example draws with less of these than the window does.
#[allow(dead_code, unused_imports)]
#[path = "../src/ui/mod.rs"]
mod ui;

use samples::{SAMPLES, Sample, disk};
use theme::{
    FeaturesExt, SP_8, SP_16, SP_24, TEXT_MD, TEXT_SM_STRONG, TextExt, Theme, ThemeChoice,
    WINDOW_DEFAULT, WINDOW_MIN, features_ui,
};
use torrents::{Options, TorrentEvent, TorrentSheet};
use ui::{Button, keyboard_root};

/// How long the example pretends to work.
const WORK: Duration = Duration::from_millis(1500);
/// Free on the disk of the folder that `Change…` finds.
const PLENTY: u64 = 1 << 41;
/// Between two keys that were given on the command line.
const KEY_PAUSE: Duration = Duration::from_millis(120);

struct Gallery {
    focus: FocusHandle,
    font: &'static str,
    /// The last thing the sheet said.
    last: SharedString,
    theme: ThemeChoice,
    folder: PathBuf,
    sheet: Option<(Entity<TorrentSheet>, [Subscription; 2])>,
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
            last: "Nothing chosen yet".into(),
            theme,
            folder: paths::Paths::detect().downloads.system,
            sheet: None,
        }
    }

    fn open(&mut self, sample: &'static Sample, window: &mut Window, cx: &mut Context<Self>) {
        let options = Options {
            folder: self.folder.clone(),
            space: Some(disk(sample.free)),
        };
        let sheet = cx.new(|cx| {
            let mut sheet = TorrentSheet::new(&(sample.torrent)(), options, window, cx);
            if sample.message.is_some() {
                sheet.set_message(sample.message.clone(), cx);
            }
            sheet
        });
        let heard = cx.subscribe_in(&sheet, window, move |this, sheet, event, window, cx| {
            this.hear(sheet, event, window, cx);
        });
        let gone = cx.subscribe(&sheet, |this, _, _: &DismissEvent, cx| {
            this.sheet = None;
            cx.notify();
        });
        self.sheet = Some((sheet, [heard, gone]));
        cx.notify();
    }

    /// Does what the window would do, as far as it can be seen in the sheet.
    fn hear(
        &mut self,
        sheet: &Entity<TorrentSheet>,
        event: &TorrentEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last = told(event).into();
        println!("{}", self.last);
        match event {
            TorrentEvent::Cancel => {}
            TorrentEvent::ChangeFolder => {
                self.folder = "/Volumes/Media Archive/Conference recordings/2026/Keynotes".into();
                let folder = self.folder.clone();
                sheet.update(cx, |sheet, cx| {
                    sheet.set_folder(folder, Some(disk(PLENTY)), cx);
                });
            }
            TorrentEvent::Download { .. } | TorrentEvent::ShowIt => {
                after_work(sheet, window, cx, |sheet, window, cx| {
                    sheet.close(window, cx);
                });
            }
        }
        cx.notify();
    }
}

/// An event in a few words: it can name thousands of files.
fn told(event: &TorrentEvent) -> String {
    match event {
        TorrentEvent::Download {
            files,
            folder,
            in_order,
        } => {
            let (first, more) = files.split_at(files.len().min(10));
            let (more, folder) = (more.len(), folder.display());
            format!("Download {first:?} and {more} more to {folder}, in order: {in_order}")
        }
        other => format!("{other:?}"),
    }
}

fn after_work(
    sheet: &Entity<TorrentSheet>,
    window: &Window,
    cx: &mut Context<Gallery>,
    act: impl FnOnce(&mut TorrentSheet, &mut Window, &mut Context<TorrentSheet>) + 'static,
) {
    let sheet = sheet.downgrade();
    cx.spawn_in(window, async move |_, cx| {
        cx.background_executor().timer(WORK).await;
        let _ = sheet.update_in(cx, act);
    })
    .detach();
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let samples = SAMPLES.iter().map(|sample| {
            Button::new(sample.name, sample.name).on_press(cx.listener(
                move |this, _, window, cx| {
                    this.open(sample, window, cx);
                    press(sample.keys.to_owned(), window, cx);
                },
            ))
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
            .child(div().text(TEXT_SM_STRONG).child("Torrent sheet"))
            .child(div().flex().flex_wrap().gap(px(SP_8)).children(samples))
            .child(div().text_color(t.text_secondary).child(self.last.clone()))
            .children(self.sheet.as_ref().map(|(sheet, _)| sheet.clone()))
    }
}

/// Opens the state that was asked for and presses the keys.
fn drive(window: WindowHandle<Gallery>, cx: &mut App) {
    let mut words = std::env::args().skip(1);
    let Some(name) = words.next() else {
        return;
    };
    let Some(sample) = SAMPLES.iter().find(|sample| sample.name == name) else {
        eprintln!("no such state: {name}");
        return;
    };
    let keys: Vec<String> = words.collect();
    let _ = window.update(cx, |gallery, window, cx| {
        gallery.open(sample, window, cx);
        press(format!("{} {}", sample.keys, keys.join(" ")), window, cx);
    });
}

/// Presses keys one after the other, as a person does.
fn press(keys: String, window: &Window, cx: &mut Context<Gallery>) {
    cx.spawn_in(window, async move |_, cx| {
        for key in keys.split_whitespace() {
            let key = match Keystroke::parse(key) {
                Ok(key) => key,
                Err(e) => {
                    eprintln!("no such key: {e}");
                    continue;
                }
            };
            cx.background_executor().timer(KEY_PAUSE).await;
            let _ = cx.update(|window, cx| window.dispatch_keystroke(key, cx));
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
