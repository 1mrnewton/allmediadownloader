//! The keyboard: the window's actions, the keys that run them, and what
//! each does. The menu bar offers the same actions.
//!
//! An action's handler is on the window only while the action would do
//! something. That is what makes its menu item enabled or not.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyWindowHandle, App, Context, Div, Focusable, KeyBinding, PromptLevel, Window, actions,
    prelude::*,
};

use super::{
    MainView, menus,
    model::{Filter, Step},
};
use crate::{input, paths::Paths, theme::KeyboardNav};

actions!(
    allmedia,
    [
        // The link field.
        FocusLink,
        AddFromClipboard,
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
        TogglePauseAll,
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
        // Nothing runs these yet, so their menu items are disabled. Whatever
        // brings one to life puts its handler on the window.
        Undo,
        Redo,
        OpenSettings,
        StartSelectedNow,
        ChooseQuality,
        DeleteFiles,
    ]
);

const PROJECT_PAGE: &str = env!("CARGO_PKG_REPOSITORY");
const NEW_ISSUE: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/issues/new");

/// Where a key counts: anywhere in the main window, in the link field, or
/// while the list has the focus.
pub(super) const WINDOW: &str = "MainWindow";
pub(super) const LINK_FIELD: &str = "LinkField";
pub(super) const LIST: &str = "DownloadList";

/// Binds the keys and the actions that work from anywhere, a minimised
/// window included. Called once, when the main window is made and before
/// the menu bar, which shows the keys.
pub(super) fn init(main: AnyWindowHandle, cx: &mut App) {
    cx.bind_keys(bindings());
    if cfg!(target_os = "macos") {
        cx.bind_keys(mac_bindings());
    }
    cx.on_action(move |_: &ShowWindow, cx| {
        on_window(main, cx, |window, _| window.activate_window())
    });
    // The system would queue a second box behind the first.
    let is_about_open = Rc::new(Cell::new(false));
    cx.on_action(move |_: &ShowAbout, cx| {
        let is_open = is_about_open.clone();
        on_window(main, cx, move |window, cx| {
            window.activate_window();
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
    cx.on_action(|_: &OpenHelp, cx| cx.open_url(PROJECT_PAGE));
    cx.on_action(|_: &ReportProblem, cx| cx.open_url(NEW_ISSUE));
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOtherApps, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
    cx.on_action(|_: &OpenDataFolder, cx| cx.open_with_system(&Paths::detect().data));
}

/// An action can arrive from inside the window's own update, where the
/// window can't be reached a second time, so this waits for its end.
fn on_window(main: AnyWindowHandle, cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
    cx.defer(move |cx| {
        let _ = main.update(cx, |_, window, cx| f(window, cx));
    });
}

const VERSION: &str = concat!("Version ", env!("CARGO_PKG_VERSION"));

fn bindings() -> Vec<KeyBinding> {
    let (window, field, list) = (Some(WINDOW), Some(LINK_FIELD), Some(LIST));
    vec![
        KeyBinding::new("secondary-l", FocusLink, window),
        KeyBinding::new("secondary-shift-v", AddFromClipboard, window),
        // The field has its own binding for this; here it is for a link
        // pasted while the list has the focus.
        KeyBinding::new("secondary-v", input::Paste, window),
        KeyBinding::new("secondary-shift-p", TogglePauseAll, window),
        KeyBinding::new("secondary-shift-r", RevealSelected, window),
        KeyBinding::new("secondary-1", FilterAll, window),
        KeyBinding::new("secondary-2", FilterActive, window),
        KeyBinding::new("secondary-3", FilterPaused, window),
        KeyBinding::new("secondary-4", FilterDone, window),
        KeyBinding::new("secondary-5", FilterNeedsAttention, window),
        KeyBinding::new("secondary-w", CloseWindow, window),
        KeyBinding::new("secondary-,", OpenSettings, window),
        KeyBinding::new("escape", LeaveLinkField, field),
        KeyBinding::new("down", FocusList, field),
        KeyBinding::new("up", SelectPrevious, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("space", ToggleSelected, list),
        KeyBinding::new("enter", OpenSelected, list),
        // The key marked Delete on a Mac, then the other one. The menu
        // shows the first.
        KeyBinding::new("backspace", RemoveSelected, list),
        KeyBinding::new("delete", RemoveSelected, list),
        KeyBinding::new("secondary-c", input::Copy, list),
        KeyBinding::new("secondary-a", input::SelectAll, list),
    ]
}

/// Keys the system's own menus have on a Mac.
fn mac_bindings() -> Vec<KeyBinding> {
    let window = Some(WINDOW);
    vec![
        KeyBinding::new("cmd-h", HideApp, window),
        KeyBinding::new("alt-cmd-h", HideOtherApps, window),
        KeyBinding::new("cmd-m", MinimiseWindow, window),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, window),
        KeyBinding::new("cmd-0", ShowWindow, window),
        KeyBinding::new("cmd-z", Undo, window),
        KeyBinding::new("shift-cmd-z", Redo, window),
    ]
}

#[cfg(test)]
pub(super) fn all_bindings() -> Vec<KeyBinding> {
    let mut all = bindings();
    all.extend(mac_bindings());
    all
}

impl MainView {
    /// What works anywhere in the window.
    pub(super) fn window_actions(&self, root: Div, cx: &mut Context<Self>) -> Div {
        let selected = self.selected();
        let can_toggle = self.list.toggle(&selected).is_some();
        let any_failed = !self.list.failed(&selected).is_empty();
        let has_file = self.selected_file().is_some();
        let can_pause_all = self.list.any_can_pause() || self.list.any_can_resume();
        root.key_context(WINDOW)
            // The ring shows while the keyboard is used and goes with the
            // first press of the mouse.
            .capture_any_mouse_down(cx.listener(|_, _, _, cx| {
                if cx.global::<KeyboardNav>().0 {
                    cx.set_global(KeyboardNav(false));
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &FocusLink, window, cx| {
                this.focus_link(window, cx);
            }))
            .on_action(cx.listener(|this, _: &AddFromClipboard, _, cx| {
                this.add_from_clipboard(cx);
            }))
            // The field takes this itself while it has the focus.
            .on_action(cx.listener(|this, paste: &input::Paste, window, cx| {
                this.focus_link(window, cx);
                this.input
                    .update(cx, |input, cx| input.paste(paste, window, cx));
            }))
            .on_action(cx.listener(|this, _: &FilterAll, _, cx| this.set_filter(Filter::All, cx)))
            .on_action(
                cx.listener(|this, _: &FilterActive, _, cx| this.set_filter(Filter::Active, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FilterPaused, _, cx| this.set_filter(Filter::Paused, cx)),
            )
            .on_action(cx.listener(|this, _: &FilterDone, _, cx| this.set_filter(Filter::Done, cx)))
            .on_action(cx.listener(|this, _: &FilterNeedsAttention, _, cx| {
                this.set_filter(Filter::NeedsAttention, cx);
            }))
            // Closing the window quits, after saving, until there is a tray
            // to stay in.
            .on_action(|_: &CloseWindow, window, cx| {
                window.dispatch_action(Box::new(crate::Quit), cx);
            })
            .on_action(|_: &MinimiseWindow, window, _| window.minimize_window())
            .on_action(|_: &ZoomWindow, window, _| window.zoom_window())
            .on_action(|_: &ToggleFullScreen, window, _| window.toggle_fullscreen())
            .when(can_pause_all, |root| {
                root.on_action(cx.listener(|this, _: &TogglePauseAll, _, cx| {
                    this.toggle_all(cx);
                }))
            })
            .when(can_toggle, |root| {
                root.on_action(cx.listener(|this, _: &ToggleFromMenu, _, cx| {
                    this.toggle_selected(cx);
                }))
            })
            .when(!selected.is_empty(), |root| {
                root.on_action(cx.listener(|this, _: &RemoveFromMenu, _, cx| {
                    this.remove_selected(cx);
                }))
            })
            .when(any_failed, |root| {
                root.on_action(cx.listener(|this, _: &RetrySelected, _, cx| {
                    let failed = this.list.failed(&this.selected());
                    this.resume_each(failed, cx);
                }))
                .on_action(cx.listener(|this, _: &CopyDetails, _, cx| {
                    let report = this.list.failure_report(&this.selected());
                    this.copy(report, "Details copied", cx);
                }))
            })
            .when(has_file, |root| {
                root.on_action(cx.listener(|this, _: &OpenFromMenu, _, cx| {
                    this.open_selected(cx);
                }))
                .on_action(cx.listener(|this, _: &RevealSelected, _, cx| {
                    if let Some(id) = this.selected_file() {
                        this.reveal(id, cx);
                    }
                }))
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
    pub(super) fn list_actions(&self, list: Div, cx: &mut Context<Self>) -> Div {
        let selected = self.selected();
        let can_toggle = self.list.toggle(&selected).is_some();
        let has_file = self.selected_file().is_some();
        list.key_context(LIST)
            .track_focus(&self.list_focus)
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(Step::Up, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(Step::Down, cx)))
            .when(!self.visible.is_empty(), |list| {
                list.on_action(cx.listener(|this, _: &input::SelectAll, _, cx| {
                    let order = this.order();
                    this.selection.select_all(&order);
                    cx.notify();
                }))
            })
            .when(can_toggle, |list| {
                list.on_action(cx.listener(|this, _: &ToggleSelected, _, cx| {
                    this.toggle_selected(cx);
                }))
            })
            .when(has_file, |list| {
                list.on_action(cx.listener(|this, _: &OpenSelected, _, cx| {
                    this.open_selected(cx);
                }))
            })
            .when(!selected.is_empty(), |list| {
                list.on_action(cx.listener(|this, _: &RemoveSelected, _, cx| {
                    this.remove_selected(cx);
                }))
                .on_action(cx.listener(|this, _: &input::Copy, _, cx| {
                    let selected = this.selected();
                    let said = if selected.len() == 1 {
                        "Link copied"
                    } else {
                        "Links copied"
                    };
                    this.copy(this.list.links(&selected), said, cx);
                }))
            })
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_file() {
            self.open(id, cx);
        }
    }

    fn focus_link(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.input.focus_handle(cx));
    }

    /// The keyboard goes to the list, if it has a row to be on.
    fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.order();
        if let Some(id) = self.selection.land(&order) {
            window.focus(&self.list_focus);
            self.keyboard_on(id, gpui::ScrollStrategy::Center, cx);
        }
    }

    fn step(&mut self, step: Step, cx: &mut Context<Self>) {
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
    fn keyboard_on(
        &mut self,
        id: allmedia_core::JobId,
        strategy: gpui::ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        cx.set_global(KeyboardNav(true));
        if let Some(at) = self.order().iter().position(|&other| other == id) {
            self.scroll.scroll_to_item(at, strategy);
        }
        cx.notify();
    }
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
