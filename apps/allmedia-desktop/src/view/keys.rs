//! The keyboard: the window's actions, the keys that run them, and what
//! each does. The menu bar offers the same actions.
//!
//! An action's handler is on the window only while the action would do
//! something. That is what makes its menu item enabled or not.

use std::{cell::Cell, rc::Rc};

use gpui::{
    Action, AnyWindowHandle, App, Context, Div, Focusable, KeyBinding, PromptLevel, Window,
    actions, prelude::*,
};

use super::{
    MainView,
    commands::Command,
    menus,
    model::{Filter, Step},
};
use crate::{REPOSITORY, input, paths::Paths, theme::KeyboardNav, tray};

actions!(
    allmedia,
    [
        // The link field.
        FocusLink,
        AddFromClipboard,
        OpenTorrentFile,
        LeaveLinkField,
        FocusList,
        // The list.
        SelectPrevious,
        SelectNext,
        ToggleSelected,
        OpenSelected,
        /// Opens as Return does. An action of its own because the menu has
        /// no character for that key.
        OpenFromMenu,
        RemoveSelected,
        /// As Space and Delete, from the menu while the list does not have
        /// the focus. Actions of their own because they have no key: there
        /// Space is a space.
        ToggleFromMenu,
        RemoveFromMenu,
        RetrySelected,
        RevealSelected,
        CopyDetails,
        DeleteFiles,
        ChooseQuality,
        ImportCookies,
        GetFreshLink,
        UseAnotherLink,
        OpenRowMenu,
        TogglePauseAll,
        // The details pane.
        ToggleDetails,
        LeaveDetails,
        // The filters.
        FilterAll,
        FilterActive,
        FilterPaused,
        FilterDone,
        FilterNeedsAttention,
        // The window and the app.
        CloseWindow,
        MinimiseWindow,
        ZoomWindow,
        ToggleFullScreen,
        ShowWindow,
        BringAllToFront,
        ShowAbout,
        HideApp,
        HideOtherApps,
        ShowAllApps,
        OpenHelp,
        ReportProblem,
        OpenDataFolder,
        OpenSettings,
        /// Nothing runs this yet, so its menu item is disabled. Whatever
        /// brings it to life puts its handler on the window.
        StartSelectedNow,
    ]
);

/// The parts of the window that keys are bound in: all of it, the link
/// field, the list, the buttons of a row in the list, and the details pane.
pub(super) const WINDOW: &str = "MainWindow";
const LINK_FIELD: &str = "LinkField";
const LIST: &str = "DownloadList";
pub(super) const ROW_BUTTONS: &str = "RowButtons";
pub(super) const DETAILS: &str = "Details";

/// Where a key counts. An open menu or dialog holds the keyboard, and it is
/// inside the window: a key bound out here would come before it.
const IN_WINDOW: &str = "MainWindow && !Menu && !Dialog";
const IN_LINK_FIELD: &str = "LinkField && !Menu && !Dialog";
const IN_LIST: &str = "DownloadList && !Menu && !Dialog";
const IN_DETAILS: &str = "Details && !Menu && !Dialog";
/// The keys that press a button, while no button of a row has the focus.
const ON_ROW: &str = "DownloadList && !RowButtons && !Menu && !Dialog";

/// Binds the keys and the actions that work from anywhere, a minimised
/// window included. Called once, when the main window is made and before
/// the menu bar, which shows the keys.
pub(super) fn init(cx: &mut App) {
    cx.bind_keys(bindings());
    if cfg!(target_os = "macos") {
        cx.bind_keys(mac_bindings());
    }
    cx.on_action(|_: &ShowWindow, cx| {
        cx.defer(|cx| {
            tray::show(cx);
        });
    });
    // The system would queue a second box behind the first.
    let is_about_open = Rc::new(Cell::new(false));
    cx.on_action(move |_: &ShowAbout, cx| {
        let is_open = is_about_open.clone();
        in_main_window(cx, move |window, cx| {
            if is_open.replace(true) {
                return;
            }
            let closed =
                window.prompt(PromptLevel::Info, menus::APP, Some(VERSION), &["Close"], cx);
            cx.spawn(async move |_| {
                // There is one button and nothing to decide.
                let _ = closed.await;
                is_open.set(false);
            })
            .detach();
        });
    });
    cx.on_action(|_: &BringAllToFront, cx| cx.activate(true));
    cx.on_action(|_: &OpenHelp, cx| cx.open_url(REPOSITORY));
    cx.on_action(|_: &ReportProblem, cx| cx.open_url(&format!("{REPOSITORY}/issues/new")));
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOtherApps, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
    cx.on_action(|_: &OpenDataFolder, cx| cx.open_with_system(&Paths::detect().data));
}

/// Shows the main window, which may be closed, and does this in it.
fn in_main_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
    cx.defer(move |cx| {
        if let Some(main) = tray::show(cx) {
            on_window(main.into(), cx, f);
        }
    });
}

/// An action can arrive from inside the window's own update, where the
/// window can't be reached a second time, so this waits for its end.
pub(super) fn on_window(
    main: AnyWindowHandle,
    cx: &mut App,
    f: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    cx.defer(move |cx| {
        let _ = main.update(cx, |_, window, cx| f(window, cx));
    });
}

const VERSION: &str = concat!("Version ", env!("CARGO_PKG_VERSION"));

fn bindings() -> Vec<KeyBinding> {
    let (window, field, list) = (Some(IN_WINDOW), Some(IN_LINK_FIELD), Some(IN_LIST));
    let on_row = Some(ON_ROW);
    let mut all = vec![
        KeyBinding::new("secondary-l", FocusLink, window),
        KeyBinding::new("secondary-shift-v", AddFromClipboard, window),
        KeyBinding::new("secondary-o", OpenTorrentFile, window),
        // The field has its own binding for this; here it is for a link
        // pasted while the list has the focus.
        KeyBinding::new("secondary-v", input::Paste, window),
        KeyBinding::new("secondary-shift-p", TogglePauseAll, window),
        KeyBinding::new("secondary-shift-r", RevealSelected, window),
        KeyBinding::new("secondary-i", ToggleDetails, window),
        KeyBinding::new("secondary-1", FilterAll, window),
        KeyBinding::new("secondary-2", FilterActive, window),
        KeyBinding::new("secondary-3", FilterPaused, window),
        KeyBinding::new("secondary-4", FilterDone, window),
        KeyBinding::new("secondary-5", FilterNeedsAttention, window),
        KeyBinding::new("secondary-w", CloseWindow, window),
        KeyBinding::new("secondary-,", OpenSettings, window),
        KeyBinding::new("escape", LeaveLinkField, field),
        KeyBinding::new("down", FocusList, field),
        // As in the empty link field.
        KeyBinding::new("escape", LeaveDetails, Some(IN_DETAILS)),
        KeyBinding::new("up", SelectPrevious, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("space", ToggleSelected, on_row),
        KeyBinding::new("enter", OpenSelected, on_row),
        // The key marked Delete on a Mac, then the other one. The menu
        // shows the first.
        KeyBinding::new("backspace", RemoveSelected, list),
        KeyBinding::new("delete", RemoveSelected, list),
        KeyBinding::new("alt-enter", OpenRowMenu, list),
        KeyBinding::new("secondary-c", input::Copy, list),
        KeyBinding::new("secondary-a", input::SelectAll, list),
    ];
    if !cfg!(target_os = "macos") {
        // The key between Alt and Ctrl on many keyboards.
        all.push(KeyBinding::new("menu", OpenRowMenu, list));
    }
    all
}

/// Keys the system's own menus have on a Mac.
fn mac_bindings() -> Vec<KeyBinding> {
    let window = Some(IN_WINDOW);
    vec![
        KeyBinding::new("cmd-h", HideApp, window),
        KeyBinding::new("alt-cmd-h", HideOtherApps, window),
        KeyBinding::new("cmd-m", MinimiseWindow, window),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, window),
        KeyBinding::new("cmd-0", ShowWindow, window),
    ]
}

#[cfg(test)]
pub(super) fn all_bindings() -> Vec<KeyBinding> {
    let mut all = bindings();
    all.extend(mac_bindings());
    all
}

/// The regions of the window in the order Tab goes through them (§5.25).
/// They are drawn in another order: the sidebar is a column of its own.
#[derive(Clone, Copy, Debug)]
pub(super) enum TabPlace {
    LinkField = 1,
    Toolbar,
    Banner,
    Nav,
    List,
    Details,
}

impl TabPlace {
    pub(super) fn index(self) -> isize {
        self as isize
    }
}

pub(super) trait TabPlaceExt: InteractiveElement {
    /// Puts the controls inside this element at their place in that order.
    /// The element is no stop itself, unless it has a focus handle that is.
    fn tab_place(self, place: TabPlace) -> Self {
        self.tab_group().tab_index(place.index()).tab_stop(false)
    }
}
impl<E: InteractiveElement> TabPlaceExt for E {}

impl MainView {
    /// What works anywhere in the window. While a menu or a dialog has the
    /// keyboard, only what is about the window itself is left: the menu bar
    /// of the system can still be reached with the mouse. Files can be dropped
    /// then too: they wait their turn, as links do that come from outside.
    pub(super) fn window_actions(&mut self, root: Div, cx: &mut Context<Self>) -> Div {
        let root = root
            .on_action(|_: &CloseWindow, _, cx| tray::close_soon(cx))
            .on_action(|_: &MinimiseWindow, window, _| window.minimize_window())
            .on_action(|_: &ZoomWindow, window, _| window.zoom_window())
            .on_action(|_: &ToggleFullScreen, window, _| window.toggle_fullscreen());
        let root = Self::takes_files(root, cx);
        if self.row_menu.is_some()
            || self.asking.is_some()
            || self.crashed.is_some()
            || self.choosing.is_open()
            || self.asks_for_cookies(cx)
            || self.linking.is_some()
        {
            return root;
        }
        let offers = self.offers();
        let allows = |command| offers.allow(command);
        let can_toggle = allows(offers.toggle);
        let can_pause_all = offers.can_pause_all || offers.can_resume_all;
        root.on_action(cx.listener(|this, _: &FocusLink, window, cx| {
            this.focus_link(window, cx);
        }))
        .on_action(cx.listener(|this, _: &AddFromClipboard, _, cx| {
            this.add_from_clipboard(cx);
        }))
        .on_action(cx.listener(|this, _: &OpenTorrentFile, _, cx| {
            this.open_torrent_files(cx);
        }))
        // The field takes this itself while it has the focus.
        .on_action(cx.listener(|this, paste: &input::Paste, window, cx| {
            this.focus_link(window, cx);
            this.input
                .update(cx, |input, cx| input.paste(paste, window, cx));
        }))
        .on_action(cx.listener(|this, _: &ToggleDetails, window, cx| {
            this.toggle_details(window, cx);
        }))
        .on_action(cx.listener(|this, _: &FilterAll, _, cx| this.set_filter(Filter::All, cx)))
        .on_action(cx.listener(|this, _: &FilterActive, _, cx| this.set_filter(Filter::Active, cx)))
        .on_action(cx.listener(|this, _: &FilterPaused, _, cx| this.set_filter(Filter::Paused, cx)))
        .on_action(cx.listener(|this, _: &FilterDone, _, cx| this.set_filter(Filter::Done, cx)))
        .on_action(cx.listener(|this, _: &FilterNeedsAttention, _, cx| {
            this.set_filter(Filter::NeedsAttention, cx);
        }))
        .when(can_pause_all, |root| {
            root.on_action(cx.listener(|this, _: &TogglePauseAll, _, cx| {
                this.toggle_all(cx);
            }))
        })
        .when(can_toggle, |root| {
            root.on_action(cx.listener(|this, _: &ToggleFromMenu, window, cx| {
                this.toggle_selected(window, cx);
            }))
        })
        .when(allows(Command::Retry), |root| {
            root.on_action(runs::<RetrySelected>(Command::Retry, cx))
        })
        .when(allows(Command::StartNow), |root| {
            root.on_action(runs::<StartSelectedNow>(Command::StartNow, cx))
        })
        .when(allows(Command::CopyDetails), |root| {
            root.on_action(runs::<CopyDetails>(Command::CopyDetails, cx))
        })
        .when(allows(Command::Open), |root| {
            root.on_action(runs::<OpenFromMenu>(Command::Open, cx))
        })
        .when(allows(Command::Reveal), |root| {
            root.on_action(runs::<RevealSelected>(Command::Reveal, cx))
        })
        .when(allows(Command::Remove), |root| {
            root.on_action(runs::<RemoveFromMenu>(Command::Remove, cx))
        })
        .when(allows(Command::DeleteFiles), |root| {
            root.on_action(runs::<DeleteFiles>(Command::DeleteFiles, cx))
        })
        .when(allows(Command::ChooseQuality), |root| {
            root.on_action(runs::<ChooseQuality>(Command::ChooseQuality, cx))
        })
        .when(allows(Command::ImportCookies), |root| {
            root.on_action(runs::<ImportCookies>(Command::ImportCookies, cx))
        })
        .when(allows(Command::FreshLink), |root| {
            root.on_action(runs::<GetFreshLink>(Command::FreshLink, cx))
        })
        .when(allows(Command::UseLink), |root| {
            root.on_action(runs::<UseAnotherLink>(Command::UseLink, cx))
        })
    }

    /// What works in the link field, beside typing.
    pub(super) fn link_field_actions<E: InteractiveElement>(
        &self,
        field: E,
        cx: &mut Context<Self>,
    ) -> E {
        field
            .key_context(LINK_FIELD)
            .on_action(cx.listener(|this, _: &LeaveLinkField, window, cx| {
                if this.input.read(cx).text().is_empty() {
                    this.focus_list(window, cx);
                } else {
                    this.input.update(cx, |input, cx| input.clear(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &FocusList, window, cx| this.focus_list(window, cx)))
    }

    /// What works while the list has the focus. The single keys are here
    /// and nowhere above: a menu item answers to its key wherever its
    /// action is on offer, and in the link field Space is a space.
    pub(super) fn list_actions(&mut self, list: Div, cx: &mut Context<Self>) -> Div {
        let offers = self.offers();
        let allows = |command| offers.allow(command);
        let can_toggle = allows(offers.toggle);
        list.key_context(LIST)
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                this.step(Step::Up, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                this.step(Step::Down, window, cx);
            }))
            .when(!self.visible.is_empty(), |list| {
                list.on_action(cx.listener(|this, _: &input::SelectAll, _, cx| {
                    let order = this.order();
                    this.selection.select_all(&order);
                    cx.notify();
                }))
            })
            .when(can_toggle, |list| {
                list.on_action(cx.listener(|this, _: &ToggleSelected, window, cx| {
                    this.toggle_selected(window, cx);
                }))
            })
            .map(|list| {
                // Return opens what there is to open: the file, the sheet of
                // a download that waits, or else the details.
                if allows(Command::Open) {
                    list.on_action(runs::<OpenSelected>(Command::Open, cx))
                } else if allows(Command::ChooseQuality) {
                    list.on_action(runs::<OpenSelected>(Command::ChooseQuality, cx))
                } else if !self.selected().is_empty() {
                    list.on_action(cx.listener(|this, _: &OpenSelected, _, cx| {
                        this.open_details(cx);
                    }))
                } else {
                    list
                }
            })
            .when(allows(Command::Remove), |list| {
                list.on_action(runs::<RemoveSelected>(Command::Remove, cx))
                    .on_action(runs::<input::Copy>(Command::CopyLink, cx))
                    .on_action(cx.listener(|this, _: &OpenRowMenu, window, cx| {
                        this.open_row_menu_by_key(window, cx);
                    }))
            })
    }

    pub(super) fn focus_link(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.input.focus_handle(cx));
    }

    /// The keyboard goes to the list, if it has a row to be on.
    pub(super) fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.order();
        if let Some(id) = self.selection.land(&order) {
            window.focus(&self.list_focus);
            self.keyboard_on(id, gpui::ScrollStrategy::Center, cx);
        }
    }

    /// The list has the focus now, by Tab or because a menu gave it back.
    pub(super) fn list_focused(&mut self, window: &Window, cx: &mut Context<Self>) {
        // It may have gone on since.
        if !self.list_focus.is_focused(window) {
            return;
        }
        let order = self.order();
        let on = self.selection.cursor();
        let is_on_row = on.is_some_and(|id| self.selection.shown(&order).contains(&id));
        if cx.global::<KeyboardNav>().0
            && !is_on_row
            && let Some(id) = self.selection.land(&order)
        {
            self.keyboard_on(id, gpui::ScrollStrategy::Center, cx);
        }
    }

    /// Selects this row, and nothing else, and brings it into view, whatever
    /// the filter was. The keyboard goes there.
    pub(super) fn show_row(
        &mut self,
        id: allmedia_core::JobId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.order().contains(&id) {
            self.set_filter(Filter::All, cx);
        }
        let Some(at) = self.order().iter().position(|&other| other == id) else {
            let gone = allmedia_core::CoreError::NoSuchJob(id);
            self.complain(super::error_text(&gone), cx);
            return;
        };
        self.selection.select(id);
        window.focus(&self.list_focus);
        self.scroll_to(at, gpui::ScrollStrategy::Center, cx);
        cx.notify();
    }

    fn step(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        // A button of the row before may have it.
        window.focus(&self.list_focus);
        let order = self.order();
        if let Some(id) = self.selection.step(step, &order) {
            // The shortest way that shows the row.
            let strategy = match step {
                Step::Up => gpui::ScrollStrategy::Top,
                Step::Down => gpui::ScrollStrategy::Bottom,
            };
            self.keyboard_on(id, strategy, cx);
        }
    }

    /// The keyboard is on this row now: it has the ring and is in view.
    pub(super) fn keyboard_on(
        &mut self,
        id: allmedia_core::JobId,
        strategy: gpui::ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        cx.set_global(KeyboardNav(true));
        if let Some(at) = self.order().iter().position(|&other| other == id) {
            self.scroll_to(at, strategy, cx);
        }
        cx.notify();
    }
}

/// A handler that runs `command` on the selected rows.
fn runs<A: Action>(
    command: Command,
    cx: &mut Context<MainView>,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    cx.listener(move |this, _: &A, window, cx| this.perform_on_selected(command, window, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_key_does_two_things_in_one_place() {
        let all = all_bindings();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                let same_place = a.predicate() == b.predicate();
                assert!(
                    !same_place || a.keystrokes() != b.keystrokes(),
                    "{:?} runs {} and {}",
                    a.keystrokes(),
                    a.action().name(),
                    b.action().name()
                );
            }
        }
    }
}
