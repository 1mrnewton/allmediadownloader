//! The icon in the menu bar or the tray, and the app that goes on when its
//! window is closed (§5.17, §5.22).
//!
//! `allmedia_tray` draws the icon and tells what was chosen in its menu. Here
//! is what the app does about both: what the icon says ([`state`]), what each
//! item of the menu does, and when the window goes and comes back
//! ([`window`]). The app begins with [`begin`], once it has its window.

mod notice;
mod state;
mod window;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use allmedia_ipc::Answer;
use allmedia_tray::{Events, LimitChoice, Panel, Tray, TrayEvent, TrayState};
use gpui::{App, BorrowAppContext, Entity, Global, Subscription, Task, Window, WindowHandle};
use tracing::info;

#[cfg(test)]
pub(crate) use self::window::close;
use self::{notice::Notice, window::Place};
pub(crate) use self::{
    state::{Download, comes_in, has_work, state},
    window::{close_soon, is_in_front, show, show_if_gone},
};
use crate::{
    cookies::words::NO_WINDOW, refused::Refused, settings::Row, settings_window, view::MainView,
};

/// Shows a file in its folder.
type Reveal = dyn Fn(&Path, &mut App);
/// Minimises the main window.
type Minimise = dyn Fn(&mut Window);

/// What this needs of the app.
pub(crate) struct Setup {
    /// The data folder.
    pub(crate) data: PathBuf,
    /// The one way out, which saves.
    pub(crate) quit: Rc<dyn Fn(&mut App)>,
    pub(crate) reveal: Rc<Reveal>,
    /// For [`Hiding::Minimise`].
    pub(crate) minimise: Rc<Minimise>,
    pub(crate) system: System,
}

/// How a system goes along with an app whose window is closed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct System {
    /// It has a place where such an app can be reached, beside the tray.
    pub(crate) has_dock: bool,
    pub(crate) hiding: Hiding,
}

/// How the window goes while the app stays: see [`window`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code, reason = "each system has one of these"))]
pub(crate) enum Hiding {
    Close,
    /// An unseen window takes its place.
    StandIn,
    Minimise,
}

impl System {
    pub(crate) const fn here() -> Self {
        Self {
            has_dock: cfg!(target_os = "macos"),
            hiding: if cfg!(target_os = "macos") {
                Hiding::Close
            } else if cfg!(target_os = "windows") {
                Hiding::StandIn
            } else {
                Hiding::Minimise
            },
        }
    }
}

/// The icon, as the app needs it. The tests put something else here.
pub(crate) trait Icon {
    /// See [`Tray::set`].
    fn set(&mut self, state: &TrayState) -> Option<Duration>;
    /// See [`Tray::flush`].
    fn flush(&mut self) -> Option<Duration>;
    /// See [`Tray::set_panel`].
    fn set_panel(&mut self, panel: Panel) -> Option<Duration>;
    /// See [`Tray::is_shown`].
    fn is_shown(&self) -> bool;
}

impl Icon for Tray {
    fn set(&mut self, state: &TrayState) -> Option<Duration> {
        self.set(state)
    }

    fn flush(&mut self) -> Option<Duration> {
        self.flush()
    }

    fn set_panel(&mut self, panel: Panel) -> Option<Duration> {
        self.set_panel(panel)
    }

    fn is_shown(&self) -> bool {
        self.is_shown()
    }
}

/// What was chosen in the menu, one after the other.
pub(crate) trait Chosen {
    /// `None` when the icon is gone.
    async fn next(&mut self) -> Option<TrayEvent>;
}

impl Chosen for Events {
    async fn next(&mut self) -> Option<TrayEvent> {
        self.next().await
    }
}

/// The one main window and the icon. The view is kept here for as long as the
/// app runs, with a window around it or without.
struct Keeper {
    setup: Setup,
    view: Entity<MainView>,
    place: Place,
    notice: Notice,
    icon: Option<Box<dyn Icon>>,
    /// Shows what the icon could not show at once.
    later: Option<Task<()>>,
    _changes: Subscription,
}

impl Global for Keeper {}

impl Keeper {
    /// Whether the app can be reached by its icon.
    fn has_icon(&self) -> bool {
        self.icon.as_ref().is_some_and(|icon| icon.is_shown())
    }
}

/// Keeps the main window from now on: it decides what closing it does. Called
/// once, when the window is open. Without an icon until there is one.
pub(crate) fn begin(main: WindowHandle<MainView>, setup: Setup, cx: &mut App) -> gpui::Result<()> {
    let view = main.update(cx, |_, window, cx| {
        window::watch(window, cx);
        cx.entity()
    })?;
    let keeper = Keeper {
        notice: Notice::new(&setup.data),
        setup,
        place: Place::Open(main),
        icon: None,
        later: None,
        // Whatever changes in the list is told here, also while there is no
        // window.
        _changes: cx.observe(&view, |_, cx| refresh(cx)),
        view,
    };
    cx.set_global(keeper);
    cx.on_app_quit(|cx| {
        window::ends(cx);
        async {}
    })
    .detach();
    Ok(())
}

/// Shows the icon, if this system has a place for it. After [`begin`], on the
/// main thread. The app does without if there is none.
pub(crate) fn show_icon(cx: &mut App) {
    let Some(state) = now(cx) else {
        return;
    };
    match Tray::new(&state, window::panel(cx)) {
        Ok((tray, chosen)) => put(Box::new(tray), chosen, cx),
        Err(e) => return info!("no icon in the tray: {e}"),
    }
    // Windows shows the icon of an app that has ended until the pointer
    // moves over it.
    cx.on_app_quit(|cx| {
        with(cx, |keeper| keeper.icon = None);
        async {}
    })
    .detach();
}

/// Has this icon show the state of the app, and does what is chosen in its
/// menu.
pub(crate) fn put(icon: Box<dyn Icon>, mut chosen: impl Chosen + 'static, cx: &mut App) {
    with(cx, |keeper| keeper.icon = Some(icon));
    refresh(cx);
    cx.spawn(async move |cx| {
        while let Some(event) = chosen.next().await {
            if cx.update(|cx| act(&event, cx)).is_err() {
                return;
            }
        }
    })
    .detach();
}

fn with<T>(cx: &mut App, f: impl FnOnce(&mut Keeper) -> T) -> Option<T> {
    cx.has_global::<Keeper>()
        .then(|| cx.update_global(|keeper: &mut Keeper, _| f(keeper)))
}

/// What the icon has to say now.
fn now(cx: &App) -> Option<TrayState> {
    let keeper = cx.try_global::<Keeper>()?;
    Some(keeper.view.read(cx).tray_state())
}

/// Tells the icon how things are. As often as anybody likes: the system hears
/// of one change a second at the most.
fn refresh(cx: &mut App) {
    if let Some(state) = now(cx) {
        on_icon(cx, |icon| icon.set(&state));
    }
}

/// Does this with the icon, and later what it has to wait for.
fn on_icon(cx: &mut App, f: impl FnOnce(&mut dyn Icon) -> Option<Duration>) {
    let wait = with(cx, |keeper| match &mut keeper.icon {
        Some(icon) => f(icon.as_mut()),
        None => None,
    })
    .flatten();
    let later = wait.map(|wait| {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(wait).await;
            let _ = cx.update(flush);
        })
    });
    with(cx, |keeper| keeper.later = later);
}

/// Shows what the icon could not show at once.
fn flush(cx: &mut App) {
    on_icon(cx, |icon| icon.flush());
}

/// Does what was chosen in the menu, once.
fn act(event: &TrayEvent, cx: &mut App) {
    let Some(keeper) = cx.try_global::<Keeper>() else {
        return;
    };
    let view = keeper.view.clone();
    match event {
        // As with a link of a second start, the window comes and shows what
        // became of it, or asks for its quality.
        TrayEvent::AddFromClipboard => {
            view.update(cx, |view, cx| view.add_from_clipboard(cx));
            show(cx);
        }
        TrayEvent::PauseAll => view.update(cx, |view, cx| view.pause_all(cx)),
        TrayEvent::ResumeAll => view.update(cx, |view, cx| view.resume_all(cx)),
        TrayEvent::SetLimit(LimitChoice::None) => {
            view.update(cx, |view, cx| view.limit_speed(0, cx));
        }
        TrayEvent::SetLimit(LimitChoice::To(limit)) => {
            view.update(cx, |view, cx| view.limit_speed(*limit, cx));
        }
        TrayEvent::SetLimit(LimitChoice::Custom) => open_settings(Some(Row::LimitDownload), cx),
        TrayEvent::ShowFile(id) => {
            let reveal = keeper.setup.reveal.clone();
            // One that is gone from the list is no news to anybody.
            let file = id
                .parse()
                .ok()
                .and_then(|id| view.update(cx, |view, cx| view.file_of(id, cx)));
            if let Some(file) = file {
                reveal(&file, cx);
            }
        }
        TrayEvent::Open => {
            show(cx);
        }
        TrayEvent::Settings => open_settings(None, cx),
        TrayEvent::Quit => {
            let quit = keeper.setup.quit.clone();
            quit(cx);
        }
    }
    // The system has turned the tick of a speed limit by itself.
    refresh(cx);
}

/// Tells the user of links of another process that were not added. They see it
/// when the window is there.
pub(crate) fn tell_refused(refused: &Refused, cx: &mut App) {
    if let Some(view) = with(cx, |keeper| keeper.view.clone()) {
        view.update(cx, |view, cx| view.opened_links_refused(refused, cx));
    }
}

/// Shows the window with one of these links in its link field.
pub(crate) fn offer_links(links: &[String], cx: &mut App) {
    if let Some(window) = show(cx) {
        let _ = window.update(cx, |view, window, cx| view.offer_links(links, window, cx));
    }
}

/// Asks the user about the cookies that the browser extension handed over for
/// the page of `site`, also while the window is closed.
pub(crate) fn take_cookies(site: String, json: Vec<u8>, answer: Answer, cx: &mut App) {
    match with(cx, |keeper| keeper.view.clone()) {
        Some(view) => view.update(cx, |view, cx| view.take_cookies(site, json, answer, cx)),
        None => {
            answer.refuse_with(NO_WINDOW);
        }
    }
}

fn open_settings(row: Option<Row>, cx: &mut App) {
    // Another app is in front while the menu is open.
    cx.activate(true);
    settings_window::open(row, cx);
}
