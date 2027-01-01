//! The format sheet with made-up videos, for looking at every state of it.
//!
//! `cargo run -p allmedia-desktop --example format_sheet` lists the states;
//! a press opens one. After `--` the first word is the state to open at once
//! and the rest are keys, so that a state can be looked at without a hand on
//! the keyboard: `-- formats tab space`. Each time a sheet opens the example
//! prints how long that took.
//!
//! `ALLMEDIA_THEME=dark` or `light` sets the theme. `ALLMEDIA_WINDOW=min`
//! opens the smallest window the app can have.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use allmedia_core::GoesTo;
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
#[path = "format_sheet/samples.rs"]
mod samples;
#[allow(dead_code)] // The app alone joins it with the core.
#[path = "../src/sheet/mod.rs"]
mod sheet;
#[allow(dead_code)]
#[path = "../src/theme.rs"]
mod theme;
// The example draws with less of these than the window does.
#[allow(dead_code, unused_imports)]
#[path = "../src/ui/mod.rs"]
mod ui;

use samples::{SAMPLES, Sample};
use sheet::{FormatSheet, Options, Preset, SheetEvent};
use theme::{
    FeaturesExt, SP_8, SP_16, SP_24, TEXT_MD, TEXT_SM_STRONG, TextExt, Theme, ThemeChoice,
    WINDOW_DEFAULT, WINDOW_MIN, features_ui,
};
use ui::{Button, keyboard_root};

/// How long the example pretends to work.
const WORK: Duration = Duration::from_millis(1500);
/// Between two keys that were given on the command line.
const KEY_PAUSE: Duration = Duration::from_millis(120);

struct Gallery {
    focus: FocusHandle,
    font: &'static str,
    /// The last thing the sheet said.
    last: SharedString,
    theme: ThemeChoice,
    folder: PathBuf,
    sheet: Option<(Entity<FormatSheet>, [Subscription; 2])>,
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
        let begun = Instant::now();
        let offer = (sample.offer)();
        // The items of a list can be of several kinds.
        let goes_to = if offer.is_for_several() {
            GoesTo::Sorted(self.folder.clone())
        } else {
            GoesTo::Folder(self.folder.join("Video"))
        };
        let options = Options {
            goes_to: Some(goes_to),
            preset: Preset::Best,
        };
        let offered = begun.elapsed();
        let sheet = cx.new(|cx| {
            let mut sheet = FormatSheet::new(offer, options, window, cx);
            sheet.set_message((sample.message)(), cx);
            (sample.then)(&mut sheet, cx);
            sheet
        });
        // The first is called before the frame with the sheet is drawn, and
        // the second before the one after it.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, _| {
                let shown = begun.elapsed();
                println!(
                    "{}: {offered:.1?} for the offer, {shown:.1?} in all",
                    sample.name
                );
            });
        });
        let heard = cx.subscribe_in(&sheet, window, move |this, sheet, event, window, cx| {
            this.hear(sample, sheet, event, window, cx);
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
        sample: &'static Sample,
        sheet: &Entity<FormatSheet>,
        event: &SheetEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last = format!("{event:?}").into();
        println!("{}", self.last);
        match event {
            SheetEvent::Cancel | SheetEvent::OpenSettings => {}
            SheetEvent::ChangeFolder => {
                self.folder = "/Volumes/Media Archive/Conference recordings/2026/Keynotes".into();
                let folder = self.folder.clone();
                sheet.update(cx, |sheet, cx| sheet.set_folder(folder, cx));
            }
            SheetEvent::Download { .. } => {
                after_work(sheet, window, cx, |sheet, window, cx| {
                    sheet.close(window, cx);
                });
            }
            SheetEvent::ReadAgain => {
                after_work(sheet, window, cx, |sheet, _, cx| {
                    sheet.set_offer((sample.offer)(), cx);
                });
            }
        }
        cx.notify();
    }
}

fn after_work(
    sheet: &Entity<FormatSheet>,
    window: &Window,
    cx: &mut Context<Gallery>,
    act: impl FnOnce(&mut FormatSheet, &mut Window, &mut Context<FormatSheet>) + 'static,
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
            .child(div().text(TEXT_SM_STRONG).child("Format sheet"))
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
