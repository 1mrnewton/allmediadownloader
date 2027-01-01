//! The main window, which goes when it is closed and comes back when it is
//! asked for. There is one at the most: every way to show it or to close it
//! comes through here, on the main thread and one after the other.
//!
//! gpui 0.2.2 cannot hide one window. So the window is closed for real, and
//! another is opened around the same view when it is to be seen again. Nothing
//! is drawn in between, for there is nothing to draw in. Two systems need more
//! than that:
//!
//! - gpui ends the app on Windows and on Linux when its last window is gone
//!   (`platform/windows/platform.rs`, `platform/linux`). On Windows an unseen
//!   window stands in for the main one.
//! - On Linux gpui shows every window that it opens, so there is no unseen
//!   one. There the window is minimised.

use allmedia_tray::Panel;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, DisplayId, EmptyView, FocusHandle, Window,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, point, px, size,
};
use tracing::{error, info};

use super::{Hiding, Keeper, on_icon, with};
use crate::{
    main_window, notices,
    settings::{Row, place_of_icon},
    settings_window,
    ui::{Toast, ToastKind},
    view::MainView,
};

/// Where the main window is.
pub(super) enum Place {
    Open(WindowHandle<MainView>),
    /// It is still there, and out of sight (Linux). It can be closed there
    /// once more, from the task bar, and a desktop may not minimise at all.
    Minimised(WindowHandle<MainView>),
    /// Closed, and the app goes on.
    Gone(Box<Back>),
}

/// How the window was when it went, for the next one to be as it was.
#[derive(Default)]
pub(super) struct Back {
    bounds: Option<WindowBounds>,
    display: Option<DisplayId>,
    focus: Option<FocusHandle>,
    /// Keeps the app from ending with its last window (Windows).
    stand_in: Option<AnyWindowHandle>,
}

impl Place {
    fn window(&self) -> Option<WindowHandle<MainView>> {
        match self {
            Self::Open(window) | Self::Minimised(window) => Some(*window),
            Self::Gone(_) => None,
        }
    }
}

/// What each main window needs when it opens: its close button asks here.
pub(super) fn watch(window: &mut Window, cx: &mut Context<MainView>) {
    window.on_window_should_close(cx, |_, cx| {
        close_soon(cx);
        false
    });
    // One that was minimised can come back without us.
    cx.observe_window_activation(window, |_, window, cx| {
        let is_active = window.is_window_active();
        cx.defer(move |cx| {
            if is_active {
                came_back(cx);
            }
            notices::main_window(is_active, cx);
        });
    })
    .detach();
}

/// Whether the main window is the one that the user works in.
pub(crate) fn is_in_front(cx: &mut App) -> bool {
    let window = with(cx, |keeper| keeper.place.window()).flatten();
    window.is_some_and(|window| {
        let is_active = window.update(cx, |_, window, _| window.is_window_active());
        is_active.unwrap_or_default()
    })
}

/// The user closes the main window: it goes and the app goes on, or the app
/// quits. In a moment, because it is asked for from inside the window.
pub(crate) fn close_soon(cx: &mut App) {
    cx.spawn(async move |cx| {
        let _ = cx.update(close);
    })
    .detach();
}

pub(crate) fn close(cx: &mut App) {
    let Some(keeper) = cx.try_global::<Keeper>() else {
        return;
    };
    if matches!(keeper.place, Place::Gone(_)) {
        return;
    }
    // A panel can go away while the app runs. Without one, and without a
    // Dock, nobody could get at the app any more.
    let is_in_reach = keeper.setup.system.has_dock || keeper.has_icon();
    let counts_down = notices::counts_down(cx);
    let goes_on = || !notices::is_ending(cx) && keeper.view.read(cx).goes_on(cx);
    if is_in_reach && (counts_down || goes_on()) {
        hide(cx);
    } else if counts_down {
        // Closing it is no answer to the question, and nobody could get at the
        // question any more.
        info!("the window stays: the app counts down");
    } else {
        let quit = keeper.setup.quit.clone();
        quit(cx);
    }
}

/// Takes the window off the screen. The app goes on.
fn hide(cx: &mut App) {
    let now = with(cx, |keeper| {
        let setup = &keeper.setup;
        let minimise = setup.minimise.clone();
        Some((keeper.place.window()?, setup.system.hiding, minimise))
    });
    let Some((window, hiding, minimise)) = now.flatten() else {
        return;
    };
    let place = if hiding == Hiding::Minimise {
        window
            .update(cx, |_, window, _| minimise(window))
            .map(|()| Place::Minimised(window))
    } else {
        // gpui tells of a click on the icon in the Dock only if the app has no
        // window at all. So the settings go with the main window, and bring it
        // along when they open ([`show_if_gone`]).
        settings_window::close(cx);
        let stand_in = match hiding {
            Hiding::StandIn => stand_in(cx),
            _ => None,
        };
        window
            .update(cx, |view, window, cx| {
                let back = Back {
                    bounds: Some(window.window_bounds()),
                    display: window.display(cx).map(|display| display.id()),
                    focus: view.leave_window(window, cx),
                    stand_in,
                };
                window.remove_window();
                back
            })
            .map(|back| Place::Gone(Box::new(back)))
    };
    match place {
        Ok(place) => {
            info!("the window is closed, and the app goes on");
            went_on(place, cx);
        }
        Err(e) => error!("the window can't be closed: {e:#}"),
    }
}

/// The app goes on without its window from here on.
fn went_on(place: Place, cx: &mut App) {
    let is_first = with(cx, |keeper| {
        keeper.place = place;
        keeper.notice.went_on()
    });
    notices::main_window(false, cx);
    if is_first == Some(true) && !notices::counts_down(cx) {
        let has_icon = with(cx, |keeper| keeper.has_icon()) == Some(true);
        // Only a Mac lets the window go without one ([`close`]).
        let place = if has_icon {
            place_of_icon()
        } else {
            "the Dock"
        };
        notices::tell_it_runs(place, cx);
    }
}

/// An unseen window, so that the main one is not the last.
fn stand_in(cx: &mut App) -> Option<AnyWindowHandle> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1.), px(1.)),
        ))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        ..Default::default()
    };
    match cx.open_window(options, |_, cx| cx.new(|_| EmptyView)) {
        Ok(window) => Some(window.into()),
        Err(e) => {
            error!("no window to stand in for the main one: {e:#}");
            None
        }
    }
}

/// Brings the main window to the front, and opens it again if it is closed.
/// `None` if that did not work. Not to be called from inside an update of a
/// window.
pub(crate) fn show(cx: &mut App) -> Option<WindowHandle<MainView>> {
    let there = with(cx, |keeper| keeper.place.window())?;
    cx.activate(true);
    if let Some(window) = there
        && (window
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
            // One that can't be reached now is no reason for a second.
            || cx.windows().contains(&window.into()))
    {
        came_back(cx);
        return Some(window);
    }
    match open_again(cx) {
        Ok(window) => {
            came_back(cx);
            Some(window)
        }
        Err(e) => {
            error!("can't open the window again: {e:#}");
            None
        }
    }
}

/// The settings are about to open. They are never the only window, as the main
/// one could not be had from the Dock then.
pub(crate) fn show_if_gone(cx: &mut App) {
    let is_gone = with(cx, |keeper| matches!(keeper.place, Place::Gone(_)));
    if is_gone == Some(true) {
        show(cx);
    }
}

fn open_again(cx: &mut App) -> gpui::Result<WindowHandle<MainView>> {
    let keeper = cx.global::<Keeper>();
    let view = keeper.view.clone();
    let (bounds, display, focus) = match &keeper.place {
        Place::Gone(back) => (back.bounds, back.display, back.focus.clone()),
        // The system has taken it away, without a word to us.
        Place::Open(_) | Place::Minimised(_) => (None, None, None),
    };
    let options = WindowOptions {
        // Of a screen that is there no more, the system takes another.
        display_id: display,
        ..main_window(bounds, cx)
    };
    let window = cx.open_window(options, |window, cx| {
        settings_window::follow_appearance(window, cx);
        window.activate_window();
        view.update(cx, |view, cx| {
            watch(window, cx);
            view.enter_window(focus.as_ref(), window, cx);
        });
        view
    })?;
    let before = with(cx, |keeper| {
        std::mem::replace(&mut keeper.place, Place::Open(window))
    });
    if let Some(Place::Gone(back)) = before
        && let Some(stand_in) = back.stand_in
    {
        let _ = stand_in.update(cx, |_, window, _| window.remove_window());
    }
    // It can be on another screen than the one before.
    let panel = panel(cx);
    on_icon(cx, |icon| icon.set_panel(panel));
    Ok(window)
}

/// The window is on the screen. If the app has gone on without it for the
/// first time, and no notification has said so, the user hears of it now.
fn came_back(cx: &mut App) {
    let now = with(cx, |keeper| {
        // News of a window that has gone since.
        let window = keeper.place.window()?;
        keeper.place = Place::Open(window);
        let told = keeper.notice.take().then(|| keeper.view.clone());
        Some((window, told))
    });
    let Some((window, told)) = now.flatten() else {
        return;
    };
    notices::has_window(window, cx);
    if let Some(view) = told
        && !notices::told_it_runs(cx)
    {
        let toast = Toast::new(ToastKind::Info, WENT_ON).action("Settings", |_, cx| {
            settings_window::open(Some(Row::OnClose), cx);
        });
        view.update(cx, |view, cx| view.show_toast(toast, cx));
    }
}

/// The app ends, perhaps without its window having come back. What a
/// notification has said is not said again after the next start.
pub(super) fn ends(cx: &mut App) {
    if notices::told_it_runs(cx) {
        with(cx, |keeper| keeper.notice.take());
    }
}

const WENT_ON: &str = "The app kept running while its window was closed.";

/// What the icon stands on, as far as the main window can tell.
pub(super) fn panel(cx: &mut App) -> Panel {
    let window = with(cx, |keeper| keeper.place.window()).flatten();
    let scale =
        window.and_then(|window| window.update(cx, |_, window, _| window.scale_factor()).ok());
    let panel = Panel::default();
    Panel {
        scale: scale.unwrap_or(panel.scale),
        ..panel
    }
}
