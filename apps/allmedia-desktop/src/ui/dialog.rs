//! Dialogs (§5.12): a decision that has to be made before anything else.
//!
//! A [`Dialog`] is a view of its own. [`Dialog::open`] moves the focus into
//! it. It emits a [`DialogEvent`] with the answer at once and [`DismissEvent`]
//! when it has faded out and is to be dropped. The window draws it over all of
//! its root, and only its toasts over it.

use std::{collections::HashMap, time::Duration};

use gpui::{
    Animation, AnimationExt, App, ClickEvent, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, Global, IntoElement, KeyDownEvent, Render, SharedString, WeakEntity,
    Window, WindowId, div, ease_out_quint, prelude::*, px, quadratic,
};

use super::{
    button::{Button, ButtonKind, ButtonSize},
    choice::Checkbox,
    focus::{DIALOG, FocusBack, cycle_focus, focus_keeper, tab_direction},
    menu::close_open_menu,
    surface::{closing_cover, fade_out, panel},
    tooltip::{cut_text, whole_text},
};
use crate::theme::{
    BUTTON_MIN_W, DIALOG_TITLE_MAX_LINES, DIALOG_W, FeaturesExt, MS_PANEL_IN, MS_PANEL_OUT,
    PANEL_RISE, R_LG, ReduceMotion, SP_8, SP_16, SP_20, TEXT_LG, TEXT_MD, TextExt, Theme,
    features_name,
};

/// The answer to a dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogEvent {
    /// The action was chosen. `option` is the state of the checkbox, `false`
    /// when there is none.
    Confirmed {
        option: bool,
    },
    Cancelled,
}

/// What a dialog says.
pub(crate) struct DialogText {
    /// Names the action: "Remove 3 downloads?" It can have the name of a file
    /// in it.
    pub(crate) title: SharedString,
    /// One or two sentences on what will happen.
    pub(crate) body: SharedString,
    /// The verb from the title: "Remove".
    pub(crate) action: SharedString,
}

pub(crate) struct Dialog {
    text: DialogText,
    /// The action deletes files or loses an unfinished download: its button
    /// is red, and Return does not press it unless it has the focus.
    danger: bool,
    /// Nobody has asked for it: see [`Dialog::open_by_itself`].
    by_itself: bool,
    option: Option<(SharedString, bool)>,
    /// The panel, which holds the focus of everything in it.
    panel: FocusHandle,
    cancel: FocusHandle,
    action: FocusHandle,
    back: FocusBack,
    answered: bool,
}

/// The dialog that opened last in each window, for the next one to take its
/// place. An entry goes with its dialog.
#[derive(Default)]
struct OpenDialogs(HashMap<WindowId, WeakEntity<Dialog>>);

impl Global for OpenDialogs {}

impl EventEmitter<DialogEvent> for Dialog {}
impl EventEmitter<DismissEvent> for Dialog {}

impl Focusable for Dialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.panel.clone()
    }
}

impl Dialog {
    /// Opens a dialog. The focus goes to the action, or to Cancel when the
    /// action is a dangerous one. A menu that is open closes. A dialog that
    /// is open is cancelled, and this one gives the focus back to where it
    /// was before that one.
    pub(crate) fn open(
        text: DialogText,
        danger: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        close_open_menu(window, cx);
        let (cancel, action) = (cx.focus_handle(), cx.focus_handle());
        let first = if danger { &cancel } else { &action };
        let here = window.window_handle().window_id();
        let before = cx
            .try_global::<OpenDialogs>()
            .and_then(|open| open.0.get(&here)?.upgrade())
            .filter(|before| !before.read(cx).answered);
        let back = match before {
            Some(before) => before.update(cx, |before, cx| before.make_way(first, window, cx)),
            None => FocusBack::take(first, window, cx),
        };
        let dialog = cx.new(|cx| {
            // The view that opened it may be dropped, and the dialog with it.
            cx.on_release_in(window, Self::give_back).detach();
            let this = cx.entity_id();
            cx.on_release(move |_, cx| {
                let open = &mut cx.default_global::<OpenDialogs>().0;
                if open.get(&here).is_some_and(|last| last.entity_id() == this) {
                    open.remove(&here);
                }
            })
            .detach();
            Self {
                text,
                danger,
                by_itself: false,
                option: None,
                panel: cx.focus_handle(),
                cancel,
                action,
                back,
                answered: false,
            }
        });
        let open = &mut cx.default_global::<OpenDialogs>().0;
        open.insert(here, dialog.downgrade());
        dialog
    }

    /// Opens a dialog that comes by itself, while the user may be typing
    /// something. So the focus goes to Cancel, and Return is no yes: it presses
    /// the action only when that has the focus. Nothing is lost by it, so the
    /// button is not red.
    pub(crate) fn open_by_itself(
        text: DialogText,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let dialog = Self::open(text, true, window, cx);
        dialog.update(cx, |dialog, _| {
            dialog.danger = false;
            dialog.by_itself = true;
        });
        dialog
    }

    /// Another dialog takes the place of this one: it is cancelled and goes
    /// at once, and `to` in the other one has the focus.
    fn make_way(
        &mut self,
        to: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> FocusBack {
        self.answered = true;
        cx.emit(DialogEvent::Cancelled);
        cx.emit(DismissEvent);
        self.back.pass_on(to, window)
    }

    #[cfg(test)]
    pub(crate) fn title(&self) -> &str {
        &self.text.title
    }

    #[cfg(test)]
    pub(crate) fn body(&self) -> &str {
        &self.text.body
    }

    /// Says something else under the title, such as how much time is left.
    pub(crate) fn set_body(&mut self, body: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.text.body = body.into();
        cx.notify();
    }

    fn give_back(&mut self, window: &mut Window, cx: &mut App) {
        // The buttons are inside the panel, but it may not have been drawn yet.
        if self.panel.contains_focused(window, cx)
            || self.cancel.is_focused(window)
            || self.action.is_focused(window)
        {
            self.back.give_back(window);
        }
    }

    /// Adds the one checkbox a dialog can have.
    pub(crate) fn set_option(
        &mut self,
        label: impl Into<SharedString>,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        self.option = Some((label.into(), on));
        cx.notify();
    }

    /// Also once the checkbox is ticked: it is about files that are deleted.
    fn is_danger(&self) -> bool {
        self.danger || self.option.as_ref().is_some_and(|(_, on)| *on)
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let option = self.option.as_ref().is_some_and(|(_, on)| *on);
        self.answer(DialogEvent::Confirmed { option }, window, cx);
    }

    /// The action's button was clicked. The second half of a double click is
    /// no answer when the first one opened the dialog under the pointer.
    fn on_action(&mut self, click: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if click.click_count() < 2 {
            self.confirm(window, cx);
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.answer(DialogEvent::Cancelled, window, cx);
    }

    fn answer(&mut self, answer: DialogEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.answered {
            return;
        }
        self.answered = true;
        self.give_back(window, cx);
        cx.emit(answer);
        fade_out(&self.panel, &self.back, window, cx);
    }

    /// Return and Escape belong to the dialog, wherever the focus is in it.
    /// Space presses the control that has the focus.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                // Held down since before the dialog opened, it is no answer.
                let is_asked_for = !self.is_danger() && !self.by_itself;
                let meant = is_asked_for || self.action.is_focused(window);
                if meant && !event.is_held {
                    self.confirm(window, cx);
                }
            }
            "escape" => {
                cx.stop_propagation();
                self.cancel(window, cx);
            }
            _ => {}
        }
    }

    /// Tab goes round inside, and no other key gets out.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if let Some(back) = tab_direction(&event.keystroke) {
            cycle_focus(&self.panel, back, window, cx);
        }
    }
}

impl Render for Dialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let kind = if self.is_danger() {
            ButtonKind::Danger
        } else {
            ButtonKind::Primary
        };
        // For the tests, which look for them by name.
        let named = |name: &'static str, button: Button| {
            div().debug_selector(move || name.into()).child(button)
        };
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(SP_8))
            .mt(px(SP_20))
            .child(named(
                "dialog cancel",
                Button::new("cancel", "Cancel")
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .focus_handle(&self.cancel)
                    .on_press(cx.listener(|dialog, _, window, cx| dialog.cancel(window, cx))),
            ))
            .child(named(
                "dialog action",
                Button::new("action", self.text.action.clone())
                    .kind(kind)
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .focus_handle(&self.action)
                    .on_press(cx.listener(Self::on_action)),
            ));
        let option =
            self.option.as_ref().map(|(label, on)| {
                div().flex().mt(px(SP_16)).child(
                    Checkbox::new("option", label.clone(), *on).on_change(cx.listener(
                        |dialog, on: &bool, _, cx| {
                            if let Some((_, option)) = &mut dialog.option {
                                *option = *on;
                                cx.notify();
                            }
                        },
                    )),
                )
            });
        let panel = panel(R_LG, &t)
            .id("panel")
            .track_focus(&self.panel)
            .key_context(DIALOG)
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .flex()
            .flex_col()
            .w(px(DIALOG_W))
            .p(px(SP_20))
            .child(
                cut_text("title", self.text.title.clone(), DIALOG_TITLE_MAX_LINES)
                    .text(TEXT_LG)
                    .features(features_name())
                    .text_color(t.text_primary),
            )
            .child(
                div()
                    .mt(px(SP_8))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .child(whole_text(self.text.body.clone())),
            )
            .children(option)
            .child(buttons)
            // While it waits for an answer, nothing behind it gets the keys.
            .child(focus_keeper(&self.panel, {
                let dialog = cx.weak_entity();
                move |cx| dialog.upgrade().is_some_and(|d| !d.read(cx).answered)
            }));

        // The scrim takes every press, and a press on it does nothing.
        let scrim = div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(t.scrim);
        if ReduceMotion::is_on(cx) {
            scrim.child(panel).into_any_element()
        } else if self.answered {
            scrim
                .child(panel)
                .child(closing_cover())
                .with_animation(
                    "out",
                    Animation::new(Duration::from_millis(MS_PANEL_OUT)).with_easing(quadratic),
                    |all, gone| all.opacity(1. - gone),
                )
                .into_any_element()
        } else {
            let rise =
                Animation::new(Duration::from_millis(MS_PANEL_IN)).with_easing(ease_out_quint());
            scrim
                .child(panel.with_animation("rise", rise.clone(), |panel, shown| {
                    panel.top(px(PANEL_RISE * (1. - shown)))
                }))
                .with_animation("in", rise, |all, shown| all.opacity(shown))
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::{testing::double_click, ui::keyboard_root};

    /// A window with a control that had the focus before the dialog.
    struct Host {
        root: FocusHandle,
        behind: FocusHandle,
        dialog: Option<Entity<Dialog>>,
        answers: Vec<DialogEvent>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            keyboard_root(div().size_full(), &self.root)
                .child(div().size_full().track_focus(&self.behind))
                .children(self.dialog.clone())
        }
    }

    /// Opens a dialog that is drawn with its way in and out.
    fn open(cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Theme::dark());
            cx.set_global(ReduceMotion(false));
        });
        let (host, cx) = cx.add_window_view(|window, cx| {
            let behind = cx.focus_handle().tab_stop(true);
            window.focus(&behind);
            Host {
                root: cx.focus_handle(),
                behind,
                dialog: None,
                answers: Vec::new(),
            }
        });
        cx.simulate_resize(size(px(1120.), px(720.)));
        host.update_in(cx, |host, window, cx| {
            let text = DialogText {
                title: "Remove 3 downloads?".into(),
                body: "They leave the list.".into(),
                action: "Remove".into(),
            };
            let dialog = Dialog::open(text, false, window, cx);
            cx.subscribe(&dialog, |host, _, answer: &DialogEvent, _| {
                host.answers.push(*answer);
            })
            .detach();
            cx.subscribe(&dialog, |host, _, _: &DismissEvent, cx| {
                host.dialog = None;
                cx.notify();
            })
            .detach();
            host.dialog = Some(dialog);
            cx.notify();
        });
        cx.run_until_parked();
        (host, cx)
    }

    fn is_behind_focused(host: &Entity<Host>, cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| host.read(cx).behind.is_focused(window))
    }

    fn wait_for_the_fade(cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(Duration::from_millis(MS_PANEL_OUT));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_double_click_answers_once_and_the_focus_goes_back(cx: &mut TestAppContext) {
        for (button, answer) in [
            ("dialog cancel", DialogEvent::Cancelled),
            ("dialog action", DialogEvent::Confirmed { option: false }),
        ] {
            let (host, cx) = open(cx);
            assert!(!is_behind_focused(&host, cx));
            let at = cx.debug_bounds(button).unwrap().center();
            double_click(at, cx);
            // The dialog can still be seen.
            assert!(host.read_with(cx, |host, _| host.dialog.is_some()));
            assert!(is_behind_focused(&host, cx), "{button}");
            wait_for_the_fade(cx);
            assert!(host.read_with(cx, |host, _| host.dialog.is_none()));
            assert!(is_behind_focused(&host, cx), "{button}");
            let answers = host.read_with(cx, |host, _| host.answers.clone());
            assert_eq!(answers, [answer]);
        }
    }

    #[gpui::test]
    fn a_dialog_on_its_way_out_does_not_keep_the_focus_that_tab_gives_it(cx: &mut TestAppContext) {
        let (host, cx) = open(cx);
        cx.simulate_keystrokes("escape");
        assert!(is_behind_focused(&host, cx));
        cx.simulate_keystrokes("tab");
        assert!(!is_behind_focused(&host, cx));
        // Nor is it asked again.
        cx.simulate_keystrokes("enter");
        let answers = host.read_with(cx, |host, _| host.answers.clone());
        assert_eq!(answers, [DialogEvent::Cancelled]);
        wait_for_the_fade(cx);
        assert!(is_behind_focused(&host, cx));
    }

    #[gpui::test]
    fn an_option_that_deletes_files_makes_the_button_red(cx: &mut TestAppContext) {
        let (host, cx) = open(cx);
        let dialog = host.read_with(cx, |host, _| host.dialog.clone().unwrap());
        assert!(!dialog.read_with(cx, |dialog, _| dialog.is_danger()));
        dialog.update(cx, |dialog, _| {
            dialog.option = Some(("Also delete the files".into(), false));
            assert!(!dialog.is_danger());
            dialog.option = Some(("Also delete the files".into(), true));
            assert!(dialog.is_danger());
        });
    }

    #[gpui::test]
    fn a_focus_that_has_gone_elsewhere_stays_there(cx: &mut TestAppContext) {
        let (host, cx) = open(cx);
        cx.simulate_keystrokes("escape");
        let root = host.read_with(cx, |host, _| host.root.clone());
        cx.update(|window, _| window.focus(&root));
        wait_for_the_fade(cx);
        assert!(cx.update(|window, _| root.is_focused(window)));
    }
}
