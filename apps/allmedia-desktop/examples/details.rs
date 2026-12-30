//! The details pane under a stand-in for the list, with made-up downloads,
//! for looking at every state of it. Nothing is downloaded. Each event is
//! printed, as the owner of the pane would hear of it.
//!
//! `cargo run -p allmedia-desktop --example details` opens the window. After
//! `--` come words, so that it can be looked at without a hand on the
//! keyboard: states from `details/samples.rs`, the tab to show, and keys.
//! `-- torrent files tab tab down space` shows the files of a torrent and
//! presses four keys there: the first Tab goes to the tabs, the second to
//! the files. `-- running speed live` goes on for as long as
//! the window is open.
//!
//! `ALLMEDIA_THEME=dark` or `light` sets the theme. `ALLMEDIA_WINDOW=min`
//! opens the smallest window, and `900x600` one of that size.

use std::time::Duration;

use gpui::{
    App, Application, Context, Entity, FocusHandle, Keystroke, Render, SharedString,
    StyleRefinement, Subscription, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions, div, point, prelude::*, px, size,
};

#[path = "../src/assets.rs"]
mod assets;
#[path = "../src/details/mod.rs"]
mod details;
#[path = "../src/fonts.rs"]
mod fonts;
#[allow(dead_code)]
#[path = "../src/format.rs"]
mod format;
#[allow(dead_code)]
#[path = "../src/input.rs"]
mod input;
#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;
#[path = "details/samples.rs"]
mod samples;
#[path = "../src/theme.rs"]
mod theme;
#[allow(dead_code, unused_imports)]
#[path = "../src/ui/mod.rs"]
mod ui;

use details::{Details, DetailsEvent, DetailsPane, Tab};
use samples::{STATES, Sample, complete, go_on};
use theme::{
    BORDER, COL_PROGRESS_W, FeaturesExt, MS_SPEED_SAMPLE, ROW_H, SIDEBAR_W, SP_8, SP_16,
    STATUS_BAR_H, TEXT_MD, TEXT_MD_STRONG, TEXT_SM, TOOLBAR_H, TRAFFIC_LIGHTS, TextExt, Theme,
    ThemeChoice, WINDOW_DEFAULT, WINDOW_MIN, features_ui,
};
use ui::{BarFill, BarRange, Motion, Stage, keyboard_root, segment_bar};

/// Between two keys that were given on the command line.
const KEY_PAUSE: Duration = Duration::from_millis(120);
/// How long a download that completes is still on its way.
const COMPLETES_AFTER: Duration = Duration::from_millis(1500);

/// The regions of the window. A view of its own, as in the app: what moves
/// over them does not have them drawn again.
struct Regions {
    pane: Entity<DetailsPane>,
    shown: bool,
    stage: Stage,
}

impl Render for Regions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let sidebar = div()
            .flex_none()
            .w(px(SIDEBAR_W))
            .h_full()
            .bg(t.bg_chrome)
            .border_r(px(BORDER))
            .border_color(t.border_hairline);
        let toolbar = div()
            .flex_none()
            .h(px(TOOLBAR_H))
            .bg(t.bg_chrome)
            .border_b(px(BORDER))
            .border_color(t.border_hairline);
        // The bar of the rows, with one range and with a list of them.
        let ranges = match self.pane.read(cx).shown() {
            Details::One(download) => {
                let ranges = download.ranges.iter().map(|range| BarRange {
                    start: range.start,
                    end: range.end,
                    work: range.work,
                });
                Some(BarFill::Ranges {
                    ranges: ranges.collect(),
                    total: download.total.unwrap_or(0),
                    live: true,
                })
            }
            Details::Nothing | Details::Several(_) => None,
        };
        let one = |fraction, live| BarFill::Range {
            fraction,
            live,
            head: live,
        };
        let rows = [
            ("A list of ranges", ranges.unwrap_or(BarFill::Empty)),
            ("One range", one(0.41, true)),
            ("Paused", one(0.73, false)),
        ];
        let rows = rows.into_iter().map(|(name, fill)| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(ROW_H))
                .px(px(SP_16))
                .gap(px(SP_16))
                .border_b(px(BORDER))
                .border_color(t.border_hairline)
                .child(div().flex_1().text(TEXT_MD_STRONG).child(name))
                .child(
                    div()
                        .flex_none()
                        .w(px(COL_PROGRESS_W))
                        .child(segment_bar(name, fill, &t)),
                )
        });
        let list = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(t.bg_sheet)
            .children(rows);
        let status = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(STATUS_BAR_H))
            .px(px(SP_16))
            .gap(px(SP_8))
            .bg(t.bg_chrome)
            .border_t(px(BORDER))
            .border_color(t.border_hairline)
            .text(TEXT_SM)
            .text_color(t.text_secondary)
            .child("Made-up downloads");
        div()
            .flex()
            .size_full()
            .child(self.stage.begin())
            .child(sidebar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(toolbar)
                    .child(list)
                    .when(self.shown, |column| column.child(self.pane.clone()))
                    .child(status),
            )
    }
}

/// Stands in for the app: hears of each event and does what can be seen.
struct Owner {
    pane: Entity<DetailsPane>,
    regions: Entity<Regions>,
    motion: Entity<Motion>,
    font: SharedString,
    focus: FocusHandle,
    second: u64,
    _events: Subscription,
}

impl Owner {
    fn new(
        asked: &mut Asked,
        font: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let stage = Stage::default();
        let sample = std::mem::take(&mut asked.sample);
        let pane = cx.new(|cx| {
            let mut pane = DetailsPane::new(stage.clone(), window, cx);
            pane.set(sample.details, cx);
            if let Some(tab) = asked.tab {
                pane.show_tab(tab, cx);
            }
            pane
        });
        let events = cx.subscribe_in(&pane, window, |owner, _, event, _, cx| {
            println!("{event:?}");
            owner.hear(*event, cx);
        });
        cx.observe_window_appearance(window, |_, window, cx| {
            cx.set_global(ThemeChoice::from_env().theme(window.appearance()));
            window.refresh();
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus);
        let owner = Self {
            regions: cx.new(|cx| {
                cx.observe(&pane, |_, _, cx| cx.notify()).detach();
                Regions {
                    pane: pane.clone(),
                    shown: true,
                    stage: stage.clone(),
                }
            }),
            motion: cx.new(|_| Motion::new(stage)),
            pane,
            font,
            focus,
            second: 1000,
            _events: events,
        };
        if sample.live {
            Self::live(cx);
        }
        if sample.completes {
            cx.spawn(async move |owner, cx| {
                cx.background_executor().timer(COMPLETES_AFTER).await;
                let _ = owner.update(cx, |owner: &mut Self, cx| {
                    owner.pane.update(cx, |pane, cx| pane.edit(complete, cx));
                });
            })
            .detach();
        }
        owner
    }

    fn live(cx: &mut Context<Self>) {
        cx.spawn(async move |owner, cx| {
            loop {
                let second = Duration::from_millis(MS_SPEED_SAMPLE);
                cx.background_executor().timer(second).await;
                let went_on = owner.update(cx, |owner, cx| {
                    owner.second += 1;
                    let second = owner.second;
                    owner.pane.update(cx, |pane, cx| {
                        pane.edit(|details| go_on(details, second), cx);
                    });
                });
                // The window is closed.
                if went_on.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn hear(&mut self, event: DetailsEvent, cx: &mut Context<Self>) {
        match event {
            DetailsEvent::TickFile { file, on } => self.pane.update(cx, |pane, cx| {
                pane.edit(
                    |details| {
                        if let Details::One(download) = details {
                            download.files[file].ticked = on;
                        }
                    },
                    cx,
                );
            }),
            DetailsEvent::Close => self.regions.update(cx, |regions, cx| {
                regions.shown = false;
                cx.notify();
            }),
            _ => {}
        }
    }
}

impl Render for Owner {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let window_size = window.viewport_size();
        let room = size(
            window_size.width - px(SIDEBAR_W),
            window_size.height - px(STATUS_BAR_H),
        );
        self.pane.update(cx, |pane, cx| pane.set_room(room, cx));
        keyboard_root(div(), &self.focus)
            .relative()
            .size_full()
            .font_family(self.font.clone())
            .features(features_ui())
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .bg(t.bg_sheet)
            .child(
                gpui::AnyView::from(self.regions.clone())
                    .cached(StyleRefinement::default().size_full()),
            )
            .child(self.motion.clone())
    }
}

/// What the words after `--` ask for.
struct Asked {
    sample: Sample,
    tab: Option<Tab>,
    keys: Vec<Keystroke>,
}

fn asked() -> Asked {
    let mut asked = Asked {
        sample: Sample::default(),
        tab: None,
        keys: Vec::new(),
    };
    // Without a word there is something to look at.
    let (_, running) = STATES[1];
    if std::env::args().len() == 1 {
        running(&mut asked.sample);
    }
    for word in std::env::args().skip(1) {
        let tab = Tab::ALL
            .into_iter()
            .find(|tab| tab.name().eq_ignore_ascii_case(&word));
        // "tab" is a key, and no tab has that name.
        if let Some((_, change)) = STATES.iter().find(|(name, _)| *name == word) {
            change(&mut asked.sample);
        } else if tab.is_some() {
            asked.tab = tab;
        } else {
            match Keystroke::parse(&word) {
                Ok(key) => asked.keys.push(key),
                Err(e) => eprintln!("no such state, tab or key: {e}"),
            }
        }
    }
    asked
}

fn press(keys: Vec<Keystroke>, window: WindowHandle<Owner>, cx: &mut App) {
    cx.spawn(async move |cx| {
        for key in keys {
            cx.background_executor().timer(KEY_PAUSE).await;
            let _ = cx.update_window(window.into(), |_, window, cx| {
                window.dispatch_keystroke(key, cx);
            });
        }
    })
    .detach();
}

/// The size from the environment.
fn window_size() -> (f32, f32) {
    let wanted = std::env::var("ALLMEDIA_WINDOW").unwrap_or_default();
    if wanted == "min" {
        return WINDOW_MIN;
    }
    let sides = wanted.split_once('x');
    let sides = sides.and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
    sides.unwrap_or(WINDOW_DEFAULT)
}

fn main() {
    Application::new()
        .with_assets(assets::Assets)
        .run(|cx: &mut App| {
            cx.on_window_closed(|cx| cx.quit()).detach();
            input::bind_keys(cx);
            let font = fonts::register(cx);
            cx.set_global(Theme::dark());
            let mut asked = asked();
            let (width, height) = window_size();
            let (lights_x, lights_y) = TRAFFIC_LIGHTS;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(size(px(width), px(height)), cx)),
                window_min_size: Some(size(px(WINDOW_MIN.0), px(WINDOW_MIN.1))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Details".into()),
                    appears_transparent: cfg!(target_os = "macos"),
                    traffic_light_position: Some(point(px(lights_x), px(lights_y))),
                }),
                ..Default::default()
            };
            let keys = std::mem::take(&mut asked.keys);
            let opened = cx.open_window(options, |window, cx| {
                cx.set_global(ThemeChoice::from_env().theme(window.appearance()));
                cx.new(|cx| Owner::new(&mut asked, font.into(), window, cx))
            });
            match opened {
                Ok(window) => {
                    cx.activate(true);
                    press(keys, window, cx);
                }
                Err(e) => {
                    eprintln!("can't open the window: {e}");
                    cx.quit();
                }
            }
        });
}
