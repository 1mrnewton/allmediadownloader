//! The settings window with made-up values, for looking at every section and
//! every state of it. Nothing is saved anywhere. Each change is printed, as
//! its owner would hear of it.
//!
//! `cargo run -p allmedia-desktop --example settings` opens the window. After
//! `--` come words, so that it can be looked at without a hand on the
//! keyboard: states from `settings/samples.rs`, the section to go to, and
//! keys. `-- full schedule tab space` has the longest texts, shows Schedule
//! and presses two keys there.
//!
//! Two changes are refused, to see what that looks like: a folder outside the
//! home folder, and a command with "missing" in it. Cookies that are imported
//! are kept in memory for as long as the window is open. The browsers are
//! those of a folder that stands in for the computer, and what is set up is
//! written there.
//!
//! `ALLMEDIA_THEME=dark` or `light` sets the theme it starts with.
//! `ALLMEDIA_WINDOW=min` opens the smallest window.

use std::time::Duration;

use allmedia_core::{
    Core, CoreConfig, Settings,
    settings::{Change, ThemeChoice as Chosen},
};
use gpui::{
    App, AppContext, Application, Context, Entity, Keystroke, Window, WindowBounds, WindowHandle,
    prelude::*, px, size,
};

#[path = "../src/assets.rs"]
mod assets;
#[allow(dead_code, unused_imports)]
#[path = "../src/browsers/mod.rs"]
mod browsers;
#[allow(dead_code, unused_imports)]
#[path = "../src/cookies/mod.rs"]
mod cookies;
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
#[path = "settings/samples.rs"]
mod samples;
#[allow(dead_code, unused_imports)]
#[path = "../src/settings/mod.rs"]
mod settings;
#[allow(dead_code)]
#[path = "../src/theme.rs"]
mod theme;
#[allow(dead_code, unused_imports)]
#[path = "../src/ui/mod.rs"]
mod ui;

use cookies::Cookies;
use samples::{STATES, Sample, found, made_up, not_ffmpeg, some_browsers};
use settings::{
    Facts, Options, Row, SettingsEvent, SettingsView, system_picker, view::Update, window_options,
};
use theme::{ReduceMotion, SETTINGS_MIN, Theme, ThemeChoice};

/// How long the example pretends to look for something.
const WORK: Duration = Duration::from_millis(1500);
/// Between two parts of a download that is not there.
const STEP: Duration = Duration::from_millis(120);
/// Between two keys that were given on the command line.
const KEY_PAUSE: Duration = Duration::from_millis(120);

/// A section on the command line, by one of its rows.
const SECTIONS: [(&str, Row); 9] = [
    ("general", Row::Theme),
    ("downloads", Row::SaveTo),
    ("speed", Row::LimitDownload),
    ("media", Row::AskQuality),
    ("browser", Row::Extension),
    ("torrents", Row::TorrentPort),
    ("schedule", Row::Scheduled),
    ("categories", Row::Categories),
    ("about", Row::Version),
];

/// Stands in for the app: hears of each change and does what can be seen.
struct Owner {
    view: Entity<SettingsView>,
    facts: Facts,
    settings: Settings,
}

impl Owner {
    fn new(
        view: Entity<SettingsView>,
        facts: Facts,
        settings: Settings,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            cx.subscribe_in(&view, window, |owner: &mut Self, _, event, window, cx| {
                println!("{event:?}");
                owner.hear(event, window, cx);
            })
            .detach();
            cx.observe_window_appearance(window, |owner, window, cx| owner.set_theme(window, cx))
                .detach();
            let mut owner = Self {
                view,
                facts,
                settings,
            };
            owner.set_theme(window, cx);
            owner
        })
    }

    fn set_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.set_global(
            ThemeChoice::System
                .or(self.settings.theme)
                .theme(window.appearance()),
        );
        window.refresh();
    }

    /// What is still being typed counts, too.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view.update(cx, |view, cx| view.settle(window, cx));
    }

    fn tell(&mut self, change: impl FnOnce(&mut Facts), cx: &mut Context<Self>) {
        change(&mut self.facts);
        let facts = self.facts.clone();
        self.view.update(cx, |view, cx| view.set_facts(facts, cx));
    }

    fn hear(&mut self, event: &SettingsEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SettingsEvent::Changed { id, change } => {
                let refusal = match change {
                    Change::SaveTo(Some(path)) if !paths::shown(path).starts_with('~') => {
                        Some("Nothing can be saved in this folder.")
                    }
                    Change::ThenRun(command) if command.contains("missing") => {
                        Some("There is no program with this name.")
                    }
                    _ => None,
                };
                let id = *id;
                if let Some(reason) = refusal {
                    println!("refused: {reason}");
                    self.view
                        .update(cx, |view, cx| view.refuse(id, reason, window, cx));
                    return;
                }
                if let Err(e) = self.settings.apply(change.clone()) {
                    eprintln!("{e}");
                }
                let now = self.settings.clone();
                self.view
                    .update(cx, |view, cx| view.confirm(id, &now, window, cx));
                self.follow(change, window, cx);
            }
            SettingsEvent::CheckForUpdates => {
                self.tell(|facts| facts.update = Update::Checking, cx);
                self.later(WORK, window, cx, |owner, _, cx| {
                    let version = "0.2.0".into();
                    owner.tell(|facts| facts.update = Update::Available { version }, cx);
                });
            }
            SettingsEvent::DownloadUpdate => self.download(0, window, cx),
            SettingsEvent::Restart => {
                let checked = "just now".into();
                self.tell(|facts| facts.update = Update::UpToDate { checked }, cx);
            }
            SettingsEvent::LookForFfmpeg
            | SettingsEvent::OpenReleasePage
            | SettingsEvent::OpenDataFolder
            | SettingsEvent::OpenCrashReports => {}
        }
    }

    /// Acts on what can be seen in this window.
    fn follow(&mut self, change: &Change, window: &mut Window, cx: &mut Context<Self>) {
        match change {
            Change::Theme(_) => self.set_theme(window, cx),
            Change::ReduceMotion(on) => cx.set_global(ReduceMotion(*on)),
            Change::Ffmpeg(path) => {
                let ffmpeg = match path {
                    None => found("/opt/homebrew/bin/ffmpeg"),
                    // The file is not looked into.
                    Some(path) if path.ends_with("ffmpeg") => found(&path.to_string_lossy()),
                    Some(_) => not_ffmpeg(),
                };
                self.tell(|facts| facts.ffmpeg = ffmpeg, cx);
            }
            _ => {}
        }
    }

    fn download(&mut self, percent: u8, window: &mut Window, cx: &mut Context<Self>) {
        let version = "0.2.0".into();
        let update = if percent < 100 {
            Update::Downloading { version, percent }
        } else {
            Update::Ready {
                version,
                is_busy: false,
            }
        };
        self.tell(|facts| facts.update = update, cx);
        if percent < 100 {
            self.later(STEP, window, cx, move |owner, window, cx| {
                owner.download(percent + 5, window, cx);
            });
        }
    }

    fn later(
        &self,
        after: Duration,
        window: &Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        cx.spawn_in(window, async move |owner, cx| {
            cx.background_executor().timer(after).await;
            // The window may be closed by now.
            let _ = owner.update_in(cx, act);
        })
        .detach();
    }
}

/// What the words after `--` ask for.
struct Asked {
    sample: Sample,
    section: Option<Row>,
    keys: Vec<Keystroke>,
}

fn asked() -> Asked {
    let mut asked = Asked {
        sample: Sample::new(),
        section: None,
        keys: Vec::new(),
    };
    for word in std::env::args().skip(1) {
        if let Some((_, change)) = STATES.iter().find(|(name, _)| *name == word) {
            change(&mut asked.sample);
        } else if let Some((_, row)) = SECTIONS.iter().find(|(name, _)| *name == word) {
            asked.section = Some(*row);
        } else {
            match Keystroke::parse(&word) {
                Ok(key) => asked.keys.push(key),
                Err(e) => eprintln!("no such state, section or key: {e}"),
            }
        }
    }
    asked
}

/// A core in memory with made-up cookies for these sites. A file that is
/// imported goes there, and is gone with the window.
fn saved_cookies(sites: &[&str], cx: &mut App) -> Option<Entity<Cookies>> {
    let core = Core::start(CoreConfig::new(std::env::temp_dir()));
    let core = core.map_err(|e| eprintln!("no cookies: {e}")).ok()?;
    let executor = cx.background_executor().clone();
    for site in sites {
        if let Err(e) = executor.block(core.import_cookies(made_up(site), *site)) {
            eprintln!("no cookies for {site}: {e}");
        }
    }
    Some(cx.new(|cx| Cookies::new(core, cx)))
}

fn press(keys: Vec<Keystroke>, window: WindowHandle<SettingsView>, cx: &mut App) {
    cx.spawn(async move |cx| {
        for key in keys {
            cx.background_executor().timer(KEY_PAUSE).await;
            let _ = cx.update_window(window.into(), |_, window, cx| {
                let is_return = key.key == "enter";
                window.dispatch_keystroke(key, cx);
                // gpui lets nobody else send that a key was let go. Another
                // key, one that does nothing, ends a press of Return as well.
                if is_return && let Ok(other) = Keystroke::parse("f20") {
                    window.dispatch_keystroke(other, cx);
                }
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
            input::bind_keys(cx);
            let font = fonts::register(cx);
            cx.set_global(Theme::dark());
            let Asked {
                mut sample,
                section,
                keys,
            } = asked();
            sample.set(Change::Theme(match ThemeChoice::from_env() {
                ThemeChoice::System => Chosen::System,
                ThemeChoice::Light => Chosen::Light,
                ThemeChoice::Dark => Chosen::Dark,
            }));
            let mut options = window_options(cx);
            if std::env::var("ALLMEDIA_WINDOW").is_ok_and(|size| size == "min") {
                let (width, height) = SETTINGS_MIN;
                options.window_bounds =
                    Some(WindowBounds::centered(size(px(width), px(height)), cx));
            }
            let opened = cx.open_window(options, |window, cx| {
                let (facts, values) = (sample.facts.clone(), sample.values.clone());
                let options = Options {
                    font,
                    downloads: paths::Paths::detect().downloads,
                    hidden: sample.hidden,
                    browsers: Some(some_browsers()),
                    cookies: saved_cookies(sample.sites, cx),
                    no_notifications: None,
                    pick_path: system_picker(),
                };
                let view = cx.new(|cx| {
                    let mut view =
                        SettingsView::new(sample.values, sample.facts, options, window, cx);
                    if let Some(row) = section {
                        view.show(row, window, cx);
                    }
                    view
                });
                let owner = Owner::new(view.clone(), facts, values, window, cx);
                window.on_window_should_close(cx, move |window, cx| {
                    owner.update(cx, |owner, cx| owner.close(window, cx));
                    true
                });
                view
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
