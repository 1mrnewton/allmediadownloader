//! The settings window in the app: when it opens, the core's answers to what
//! is changed in it, and what of the app itself follows the settings.
//!
//! The window shows ([`crate::settings`]) and the core decides. Every change
//! goes to the core, and the window shows it once the core has made it. A
//! change that comes from elsewhere arrives as an event of the core.

use std::{
    fs,
    path::{Path, PathBuf},
    pin::Pin,
    rc::Rc,
    sync::Arc,
    task::{Context as Polling, Poll, Waker},
};

use allmedia_core::{
    Conditions, CoreError, CoreEvent, CoreHandle, Settings,
    settings::{Change, Field},
};
use gpui::{
    App, AsyncApp, Context, Entity, Focusable, Global, KeyBinding, Render, Subscription, Task,
    WeakEntity, Window, WindowHandle, WindowOptions, div, prelude::*,
};
use tokio::sync::{
    broadcast::{Receiver, error::RecvError},
    mpsc,
};
use tracing::{error, warn};

use crate::{
    APP_ID, browsers,
    cookies::Cookies,
    notices,
    paths::SaveFolder,
    settings::{
        ChangeId, Facts, Ffmpeg, NO_UPDATES, Options, PickPath, Row, SettingsEvent, SettingsView,
        Update, WAITING, window_options,
    },
    theme::{ReduceMotion, Theme, ThemeChoice},
    title_bar, tray, updates,
    view::{
        CloseWindow, HideApp, HideOtherApps, MainView, MinimiseWindow, OpenSettings, ShowWindow,
        ToggleFullScreen, ZoomWindow, can_write, error_text,
    },
};

/// Opens a file or a folder with the system.
pub(crate) type OpenPath = Rc<dyn Fn(&Path, &mut App)>;

/// Looks whether files can be saved in a folder, beside the interface.
pub(crate) type TryFolder = Rc<dyn Fn(PathBuf, &App) -> Task<bool>>;

/// By making a file in it.
pub(crate) fn try_folder() -> TryFolder {
    Rc::new(|folder, cx| {
        cx.background_executor()
            .spawn(async move { can_write(&folder) })
    })
}

/// What the settings need of the app.
pub(crate) struct Setup {
    pub(crate) core: CoreHandle,
    /// The browsers whose extension speaks to the app.
    pub(crate) browsers: browsers::Setup,
    /// The same list as in the main window.
    pub(crate) cookies: Entity<Cookies>,
    pub(crate) font: &'static str,
    /// The data folder.
    pub(crate) data: PathBuf,
    pub(crate) downloads: SaveFolder,
    /// The theme that the environment forces for this run.
    pub(crate) forced: ThemeChoice,
    pub(crate) pick_path: PickPath,
    pub(crate) open_path: OpenPath,
    pub(crate) try_folder: TryFolder,
}

/// The settings as the app follows them, and their window while it is open.
struct Keeper {
    setup: Setup,
    main: Entity<MainView>,
    now: Arc<Settings>,
    facts: Facts,
    open: Option<Open>,
    /// The look for ffmpeg that counts.
    look: Option<Task<()>>,
    /// How many folders were chosen for downloads, here or in the banner of
    /// the main window, and which of these choices the core has been given
    /// last. One look can take much longer than the next, and an older choice
    /// never comes after a newer one.
    folders_chosen: u64,
    folder_made: u64,
    /// The changes of the window that the core has made.
    made: mpsc::UnboundedSender<ChangeId>,
    _events: Task<()>,
}

struct Open {
    window: WindowHandle<Frame>,
    /// Kept beside the window: what it says last is heard after it is gone.
    view: Entity<SettingsView>,
    _heard: Subscription,
}

struct TheKeeper(Entity<Keeper>);
impl Global for TheKeeper {}

const WINDOW: &str = "SettingsWindow";
const IN_WINDOW: &str = "SettingsWindow && !Menu && !Dialog";

/// Has the app look as these settings say. Before there is a window, so that
/// its first frame does.
pub(crate) fn follow_look(now: &Settings, forced: ThemeChoice, cx: &mut App) {
    let choice = forced.or(now.theme);
    cx.set_global(choice);
    // First, for it changes what the system says of the app's appearance.
    title_bar::follow(choice, cx);
    cx.set_global::<Theme>(choice.theme(cx.window_appearance()));
    cx.set_global(ReduceMotion(now.reduce_motion));
}

/// Follows the settings from now on, and opens their window when it is asked
/// for. Called once, when there is the main window. `main` is the view in it.
pub(crate) fn begin(setup: Setup, now: Arc<Settings>, main: Entity<MainView>, cx: &mut App) {
    let window = Some(IN_WINDOW);
    cx.bind_keys([
        KeyBinding::new("secondary-w", CloseWindow, window),
        KeyBinding::new("secondary-,", OpenSettings, window),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-m", MinimiseWindow, window),
            KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, window),
            KeyBinding::new("cmd-h", HideApp, window),
            KeyBinding::new("alt-cmd-h", HideOtherApps, window),
            KeyBinding::new("cmd-0", ShowWindow, window),
        ]);
    }
    let core = setup.core.clone();
    let events = core.subscribe();
    let (made, heard) = mpsc::unbounded_channel();
    let keeper = cx.new(|cx| Keeper {
        main,
        facts: Facts {
            version: env!("CARGO_PKG_VERSION").into(),
            update: NO_UPDATES,
            ffmpeg: Ffmpeg::LOOKING,
            taken_port: None,
        },
        setup,
        now,
        open: None,
        look: None,
        folders_chosen: 0,
        folder_made: 0,
        made,
        _events: cx.spawn(async move |this, cx| {
            pump(core, events, heard, this, cx).await;
        }),
    });
    cx.set_global(TheKeeper(keeper));
    cx.on_action(|_: &OpenSettings, cx| open(None, cx));
}

/// Reads the settings each time they have changed, and tells the keeper of
/// them, with the change of the window that was made if that was why.
///
/// All that is known of the settings comes through here, one after the other.
/// What an event brings along, and what is read after a change, could arrive
/// in another order than it came to be.
async fn pump(
    core: CoreHandle,
    mut events: Receiver<CoreEvent>,
    mut made: mpsc::UnboundedReceiver<ChangeId>,
    keeper: WeakEntity<Keeper>,
    cx: &mut AsyncApp,
) {
    // It may have been told before anybody listened, or while nobody did.
    let mut has_missed = true;
    loop {
        if std::mem::take(&mut has_missed) {
            let Ok(now) = core.conditions().await else {
                return;
            };
            let told = keeper.update(cx, |keeper, cx| keeper.follow_port(&now, cx));
            if told.is_err() {
                return;
            }
        }
        let id = tokio::select! {
            event = events.recv() => match event {
                Ok(CoreEvent::Settings(_)) => None,
                Ok(CoreEvent::Conditions(now)) => {
                    match keeper.update(cx, |keeper, cx| keeper.follow_port(&now, cx)) {
                        Ok(()) => continue,
                        Err(_) => return,
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    has_missed = true;
                    None
                }
                Ok(_) => continue,
                Err(RecvError::Closed) => return,
            },
            Some(id) = made.recv() => Some(id),
        };
        let Ok(now) = core.settings().await else {
            return;
        };
        let told = keeper.update(cx, |keeper, cx| {
            keeper.follow(now.clone(), cx);
            if let Some(id) = id {
                keeper.on_window(cx, |view, window, cx| view.confirm(id, &now, window, cx));
            }
        });
        if told.is_err() {
            return;
        }
    }
}

/// Opens the window, or brings the one that is open to the front. With a row
/// it goes to the section that has it. The main window is behind it: it opens
/// first if it is closed.
///
/// It can be asked for from inside another window's update, so this waits for
/// the end of that.
pub(crate) fn open(row: Option<Row>, cx: &mut App) {
    cx.defer(move |cx| {
        let Some(TheKeeper(keeper)) = cx.try_global() else {
            return;
        };
        let keeper = keeper.clone();
        tray::show_if_gone(cx);
        if let Some((window, view)) = opened(&keeper, cx) {
            let shown = window.update(cx, |_, window, cx| {
                window.activate_window();
                if let Some(row) = row {
                    view.update(cx, |view, cx| view.show(row, window, cx));
                }
            });
            if shown.is_ok() {
                return;
            }
        }
        if let Err(e) = open_anew(&keeper, row, cx) {
            error!("can't open the settings: {e:#}");
        }
    });
}

fn opened(
    keeper: &Entity<Keeper>,
    cx: &App,
) -> Option<(WindowHandle<Frame>, Entity<SettingsView>)> {
    let open = keeper.read(cx).open.as_ref()?;
    Some((open.window, open.view.clone()))
}

fn open_anew(keeper: &Entity<Keeper>, row: Option<Row>, cx: &mut App) -> gpui::Result<()> {
    let this = keeper.read(cx);
    let (now, facts, font) = (this.now.clone(), this.facts.clone(), this.setup.font);
    let options = Options {
        font,
        downloads: this.setup.downloads.clone(),
        hidden: WAITING.iter().map(|(row, _)| *row).collect(),
        browsers: Some(this.setup.browsers.clone()),
        cookies: Some(this.setup.cookies.clone()),
        no_notifications: notices::why_none(cx),
        pick_path: this.setup.pick_path.clone(),
    };
    let window_options = WindowOptions {
        app_id: Some(APP_ID.into()),
        ..window_options(cx)
    };
    let window = cx.open_window(window_options, |window, cx| {
        follow_appearance(window, cx);
        window.activate_window();
        let view = cx.new(|cx| {
            let mut view = SettingsView::new((*now).clone(), facts, options, window, cx);
            if let Some(row) = row {
                view.show(row, window, cx);
            }
            view
        });
        window.on_window_should_close(cx, {
            let view = view.clone();
            move |window, cx| {
                settle(&view, window, cx);
                true
            }
        });
        cx.new(|_| Frame { view })
    })?;
    let view = window.read_with(cx, |frame, _| frame.view.clone())?;
    keeper.update(cx, |this, cx| {
        let heard = cx.subscribe(&view, Keeper::on_event);
        this.open = Some(Open {
            window,
            view,
            _heard: heard,
        });
        this.look(false, cx);
    });
    Ok(())
}

/// Takes what is typed in the window before it goes, and forgets the window
/// once that has been heard.
fn settle(view: &Entity<SettingsView>, window: &mut Window, cx: &mut App) {
    view.update(cx, |view, cx| view.settle(window, cx));
    let view = view.clone();
    cx.defer(move |cx| {
        let Some(TheKeeper(keeper)) = cx.try_global() else {
            return;
        };
        keeper.clone().update(cx, |this, _| {
            // Another one may be open by now.
            if this.open.as_ref().is_some_and(|open| open.view == view) {
                this.open = None;
            }
        });
    });
}

/// Closes the window, if it is open, because the app is closing or goes on
/// without its windows. What was typed in it has been given to the core at the
/// end of the effects that come of this, so the core is to be stopped in a
/// [`App::defer`] after it. Not to be called from inside an update of a window.
pub(crate) fn close(cx: &mut App) {
    let Some(TheKeeper(keeper)) = cx.try_global() else {
        return;
    };
    if let Some((window, view)) = opened(&keeper.clone(), cx) {
        let _ = window.update(cx, |_, window, cx| {
            settle(&view, window, cx);
            window.remove_window();
        });
    }
}

/// The main window gives the core another folder for downloads. That is newer
/// than what was chosen in the settings and is still looked at.
pub(crate) fn folder_chosen_elsewhere(cx: &mut App) {
    let Some(TheKeeper(keeper)) = cx.try_global() else {
        return;
    };
    keeper.clone().update(cx, |this, _| {
        this.folders_chosen += 1;
        this.folder_made = this.folders_chosen;
    });
}

/// What is known of a newer version is this now. Not to be called from inside an
/// update of the window.
pub(crate) fn set_update(update: Update, cx: &mut App) {
    let Some(TheKeeper(keeper)) = cx.try_global() else {
        return;
    };
    keeper.clone().update(cx, |this, cx| {
        if this.facts.update != update {
            this.facts.update = update;
            this.tell_facts(cx);
        }
    });
}

/// Sets the theme from the window's appearance, now and whenever the system
/// switches between light and dark. Replacing the global and redrawing the
/// window re-themes every surface in one frame.
pub(crate) fn follow_appearance(window: &mut Window, cx: &mut App) {
    fn follow(window: &mut Window, cx: &mut App) {
        let choice = *cx.global::<ThemeChoice>();
        cx.set_global::<Theme>(choice.theme(window.appearance()));
    }
    follow(window, cx);
    window
        .observe_window_appearance(|window, cx| {
            follow(window, cx);
            window.refresh();
        })
        .detach();
}

impl Keeper {
    /// The settings are these now, whoever has changed them.
    fn follow(&mut self, now: Arc<Settings>, cx: &mut Context<Self>) {
        let before = std::mem::replace(&mut self.now, now.clone());
        let is_new = |field| before.get(field) != now.get(field);
        if is_new(Field::Theme) || is_new(Field::ReduceMotion) {
            follow_look(&now, self.setup.forced, cx);
            cx.refresh_windows();
        }
        self.on_window(cx, |view, window, cx| view.set(&now, window, cx));
        if is_new(Field::Ffmpeg) {
            self.look(false, cx);
        }
        if is_new(Field::CheckUpdates) {
            updates::set_automatic(now.check_updates, cx);
        }
    }

    /// Whether torrents have the port of the settings in this run.
    fn follow_port(&mut self, now: &Conditions, cx: &mut Context<Self>) {
        if self.facts.taken_port != now.taken_port {
            self.facts.taken_port = now.taken_port;
            self.tell_facts(cx);
        }
    }

    /// Does this in the window, if it is open. Not from inside an update of
    /// that window; its events arrive after it.
    fn on_window(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SettingsView, &mut Window, &mut Context<SettingsView>),
    ) {
        if let Some(Open { window, view, .. }) = &self.open {
            // It is an error if the window has been closed.
            let _ = window.update(cx, |_, window, cx| {
                view.update(cx, |view, cx| f(view, window, cx));
            });
        }
    }

    fn on_event(&mut self, _: Entity<SettingsView>, event: &SettingsEvent, cx: &mut Context<Self>) {
        match event {
            SettingsEvent::Changed { id, change } => self.check(*id, change.clone(), cx),
            SettingsEvent::LookForFfmpeg => self.look(true, cx),
            SettingsEvent::OpenDataFolder => (self.setup.open_path)(&self.setup.data, cx),
            SettingsEvent::OpenCrashReports => {
                let folder = self.setup.data.join("crashes");
                // There is none before the first run that watched for one.
                if let Err(e) = fs::create_dir_all(&folder) {
                    warn!("no folder for crash reports: {e}");
                }
                (self.setup.open_path)(&folder, cx);
            }
            SettingsEvent::CheckForUpdates => updates::check(cx),
            SettingsEvent::DownloadUpdate => updates::download(cx),
            SettingsEvent::OpenReleasePage => updates::open_release_page(cx),
            SettingsEvent::Restart => updates::restart(cx),
        }
    }

    /// Looks whether files can be saved in a folder before it is the one for
    /// them. The core takes any whole path: only a try can tell.
    fn check(&mut self, id: ChangeId, change: Change, cx: &mut Context<Self>) {
        let folder = match &change {
            Change::SaveTo(None) => &self.setup.downloads.system,
            // Of one that is no whole path the core says what is wrong.
            Change::SaveTo(Some(folder)) if folder.is_absolute() => folder,
            _ => return self.make(id, change, cx),
        };
        let look = (self.setup.try_folder)(folder.clone(), cx);
        self.folders_chosen += 1;
        let choice = self.folders_chosen;
        cx.spawn(async move |this, cx| {
            let can = look.await;
            let _ = this.update(cx, |this, cx| {
                if choice < this.folder_made {
                    // A newer one counts by now. The window hears that this
                    // one is settled, and shows the settings as they are.
                    let _ = this.made.send(id);
                    return;
                }
                if can {
                    this.folder_made = choice;
                    return this.make(id, change, cx);
                }
                this.on_window(cx, |view, window, cx| {
                    view.refuse(id, NO_FOLDER, window, cx);
                });
            });
        })
        .detach();
    }

    /// Has the core make a change, and answers the window.
    fn make(&mut self, id: ChangeId, change: Change, cx: &mut Context<Self>) {
        let core = self.setup.core.clone();
        let mut made = Box::pin(async move { core.change_setting(change).await });
        // The core has it when this returns, also if the app is on its way
        // out and nobody waits for the answer.
        let first = poll_once(made.as_mut());
        cx.spawn(async move |this, cx| {
            let made = match first {
                Poll::Ready(made) => made,
                Poll::Pending => made.await,
            };
            let _ = this.update(cx, |this, cx| match made {
                Ok(()) => {
                    // Whoever listens is part of the keeper.
                    let _ = this.made.send(id);
                }
                Err(e) => {
                    warn!("a setting was not changed: {e}");
                    this.on_window(cx, |view, window, cx| {
                        view.refuse(id, refusal(&e), window, cx);
                    });
                }
            });
        })
        .detach();
    }

    /// Asks the core about ffmpeg. With `again` it looks anew.
    fn look(&mut self, again: bool, cx: &mut Context<Self>) {
        self.know(Ffmpeg::LOOKING, cx);
        let core = self.setup.core.clone();
        self.look = Some(cx.spawn(async move |this, cx| {
            // The core is stopping. There is nothing left to tell.
            let Ok(found) = core.ffmpeg(again).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.know(Ffmpeg::of(&found, this.now.ffmpeg.as_deref()), cx);
                let is_there = this.facts.ffmpeg.is_found();
                this.main.update(cx, |main, cx| {
                    main.ffmpeg_was_looked_for(is_there, cx);
                });
            });
        }));
    }

    fn know(&mut self, ffmpeg: Ffmpeg, cx: &mut Context<Self>) {
        self.facts.ffmpeg = ffmpeg;
        self.tell_facts(cx);
    }

    fn tell_facts(&self, cx: &mut Context<Self>) {
        let facts = self.facts.clone();
        self.on_window(cx, |view, _, cx| view.set_facts(facts, cx));
    }
}

fn poll_once<T>(future: Pin<&mut impl Future<Output = T>>) -> Poll<T> {
    future.poll(&mut Polling::from_waker(Waker::noop()))
}

const NO_FOLDER: &str = "Files can’t be saved to this folder. Choose another one.";

/// Why the core did not make a change, in one sentence for its row.
fn refusal(error: &CoreError) -> String {
    match error {
        CoreError::InvalidSetting(wrong) => match wrong.field {
            Field::SaveTo => NO_FOLDER,
            Field::Ffmpeg => "The app can’t use this file. Choose another one.",
            // The fields have looked at everything else.
            Field::Times => "There is no room for more times. Remove one first.",
            Field::Categories => "There is no room for this category. Delete another one first.",
            _ => "The app can’t use this value.",
        }
        .to_owned(),
        CoreError::Store(_) | CoreError::NotSaved(_) => {
            "Couldn’t save this setting. Open the log for details.".to_owned()
        }
        CoreError::Shutdown => "The app is closing, so nothing can be changed.".to_owned(),
        other => error_text(other),
    }
}

/// The root of the window: the settings, and what can be done with any window.
pub(crate) struct Frame {
    view: Entity<SettingsView>,
}

impl Focusable for Frame {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.view.focus_handle(cx)
    }
}

impl Render for Frame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let view = self.view.clone();
        div()
            .key_context(WINDOW)
            .size_full()
            .on_action(move |_: &CloseWindow, window, cx| {
                settle(&view, window, cx);
                window.remove_window();
            })
            .on_action(|_: &MinimiseWindow, window, _| window.minimize_window())
            .on_action(|_: &ZoomWindow, window, _| window.zoom_window())
            .on_action(|_: &ToggleFullScreen, window, _| window.toggle_fullscreen())
            .child(self.view.clone())
    }
}

/// What About says of a newer version.
#[cfg(test)]
pub(crate) fn update(cx: &App) -> Update {
    let TheKeeper(keeper) = cx.global();
    keeper.read(cx).facts.update.clone()
}

/// The window and what it shows, while it is open.
#[cfg(test)]
pub(crate) fn shown(cx: &App) -> Option<(gpui::AnyWindowHandle, Entity<SettingsView>)> {
    let TheKeeper(keeper) = cx.try_global()?;
    opened(keeper, cx).map(|(window, view)| (window.into(), view))
}
