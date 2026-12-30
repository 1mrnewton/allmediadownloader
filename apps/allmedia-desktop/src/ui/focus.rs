//! Keyboard focus: who draws the ring, when it shows, and the keys that move
//! it. Every control takes its focus handle and its ring from here.

use std::rc::Rc;

use gpui::{
    App, ClickEvent, DispatchPhase, Div, ElementId, FocusHandle, KeyDownEvent, Keystroke,
    MouseDownEvent, Window, canvas,
    prelude::{FluentBuilder, *},
    px,
};

use crate::theme::{KeyboardNav, Ring, focus_ring};

/// The key contexts of the two things that hold the keyboard while they are
/// open. The window leaves the focus alone as long as one of them is there.
pub(crate) const MENU: &str = "Menu";
pub(crate) const DIALOG: &str = "Dialog";

/// What a button does when it is pressed, with the mouse or a key.
pub(super) type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// The focus handle of a control: the caller's own, or one that lives as long
/// as the control is drawn under this `id`. A disabled control keeps its
/// handle and is not a tab stop.
pub(super) fn control_focus(
    id: &ElementId,
    given: Option<FocusHandle>,
    enabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> FocusHandle {
    given
        .unwrap_or_else(|| {
            window
                .use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle())
                .read(cx)
                .clone()
        })
        .tab_stop(enabled)
}

/// The ring of a control, while it should be seen: the control has the focus,
/// the user is moving with the keyboard, and the window is the active one.
/// The control is `relative()` and adds this as its last child.
///
/// A control that is disabled while it has the focus keeps it, so that Tab
/// goes on from there, but shows no ring: it can't be used. `focus` comes from
/// [`control_focus`] and knows.
///
/// `border` is the width of the control's own border, or 0. An absolute child
/// is placed from the inside of that border, and the ring's distance counts
/// from the outside, so without it the gap would be a pixel short.
pub(super) fn ring(
    focus: &FocusHandle,
    placement: Ring,
    radius: f32,
    border: f32,
    window: &Window,
    cx: &App,
) -> Option<Div> {
    (focus.tab_stop && shows_ring(focus, window, cx))
        .then(|| focus_ring(placement, radius, cx).m(px(-border)))
}

/// Whether the ring of what has this focus is seen: only of what has the
/// focus, in the active window, and while the user moves with the keyboard.
/// It does not ask whether the control can be used, as [`ring`] does.
pub(crate) fn shows_ring(focus: &FocusHandle, window: &Window, cx: &App) -> bool {
    focus.is_focused(window) && window.is_window_active() && is_keyboard_nav(cx)
}

/// Whether the last move was made with the keyboard.
pub(crate) fn is_keyboard_nav(cx: &App) -> bool {
    cx.try_global::<KeyboardNav>().is_some_and(|nav| nav.0)
}

fn set_keyboard_nav(on: bool, window: &mut Window, cx: &mut App) {
    if is_keyboard_nav(cx) != on {
        cx.set_global(KeyboardNav(on));
        window.refresh();
    }
}

/// Makes `root`, the outermost element of a window, move the focus with Tab
/// and Shift-Tab and keep the [`KeyboardNav`] flag. A dialog and a menu take
/// Tab before it gets here.
///
/// `focus` is the root's own handle, not a tab stop. It holds the focus while
/// no control does: without a focused element gpui sends keys past every
/// listener, so in a new window Tab would do nothing. The same goes for a
/// focused control that is no longer drawn.
pub(crate) fn keyboard_root<E>(root: E, focus: &FocusHandle) -> E
where
    E: InteractiveElement + ParentElement,
{
    let focus = focus.clone();
    root.track_focus(&focus)
        .capture_key_down(|event, window, cx| {
            if moves_focus(&event.keystroke) {
                set_keyboard_nav(true, window, cx);
            }
        })
        .on_key_down(|event, window, cx| {
            if let Some(back) = tab_direction(&event.keystroke) {
                if back {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                cx.stop_propagation();
            }
        })
        .child(focus_keeper(&focus, |_| true))
        // Listens to the window, not to an element: a press on a menu or a
        // dialog, which cover this root, counts as well.
        .child(
            canvas(
                |_, _, _| (),
                |_, (), window, _| {
                    window.on_mouse_event(|_: &MouseDownEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture {
                            set_keyboard_nav(false, window, cx);
                        }
                    });
                },
            )
            .absolute(),
        )
}

/// An unseen child that gives the focus to `home` whenever nothing drawn
/// inside `home` has it. It is not taken from an open menu or dialog: that
/// one may stand over `home`.
///
/// It looks after the frame it was drawn in. By then `wanted` may have become
/// false: a dialog that was answered must not take back the focus it has just
/// given away.
pub(crate) fn focus_keeper<W>(home: &FocusHandle, wanted: W) -> impl IntoElement + use<W>
where
    W: Fn(&App) -> bool + 'static,
{
    focus_keeper_in(home, home, wanted)
}

/// The same for a `panel` with a control that is the place to go on from:
/// `home`, inside it, gets the focus instead of the panel as a whole.
pub(crate) fn focus_keeper_in<W>(
    panel: &FocusHandle,
    home: &FocusHandle,
    wanted: W,
) -> impl IntoElement + use<W>
where
    W: Fn(&App) -> bool + 'static,
{
    let (panel, home) = (panel.clone(), home.clone());
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            window.on_next_frame(move |window, cx| keep_focus(panel, home, wanted, window, cx));
        },
    )
    .absolute()
}

fn keep_focus(
    panel: FocusHandle,
    home: FocusHandle,
    wanted: impl Fn(&App) -> bool + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let lost = window.focused(cx);
    let held = in_menu(window) || has_context(window, DIALOG);
    if held || !wanted(cx) || panel.contains_focused(window, cx) {
        return;
    }
    // A menu or a dialog that has just taken the focus is drawn only now:
    // look once more after that.
    window.on_next_frame(move |window, cx| {
        if window.focused(cx) == lost && wanted(cx) {
            go_home(&panel, &home, window, cx);
        }
    });
    window.refresh();
}

fn go_home(panel: &FocusHandle, home: &FocusHandle, window: &mut Window, cx: &App) {
    if !panel.contains_focused(window, cx) {
        window.focus(home);
    }
}

/// Whether an open menu has the keyboard.
pub(crate) fn in_menu(window: &Window) -> bool {
    has_context(window, MENU)
}

fn has_context(window: &Window, name: &str) -> bool {
    let stack = window.context_stack();
    stack.iter().any(|context| context.contains(name))
}

/// What had the focus before a menu or a dialog took it, and gets it back.
#[derive(Clone)]
pub(crate) struct FocusBack(Option<FocusHandle>);

impl FocusBack {
    /// Gives the focus to `to` and remembers what had it.
    pub(crate) fn take(to: &FocusHandle, window: &mut Window, cx: &mut App) -> Self {
        let back = window.focused(cx);
        // When a mouse press opens it, the element under the pointer would
        // take the focus back.
        window.prevent_default();
        window.focus(to);
        Self(back)
    }

    /// Gives the focus to `to` instead, and what had it at first is still
    /// what gets it back: one panel has taken the place of another.
    pub(super) fn pass_on(&self, to: &FocusHandle, window: &mut Window) -> Self {
        window.prevent_default();
        window.focus(to);
        self.clone()
    }

    /// Gives the focus back. The caller has made sure that it is still there
    /// to be given: when it has gone somewhere else, it stays there.
    ///
    /// A panel does this when it closes, and once more when it is gone if a
    /// press or Tab has given it the focus in between.
    pub(crate) fn give_back(&self, window: &mut Window) {
        match &self.0 {
            Some(back) => window.focus(back),
            None => window.blur(),
        }
    }
}

/// Moves the focus to the next control inside `panel`, or the one before.
/// After the last comes the first.
pub(crate) fn cycle_focus(panel: &FocusHandle, back: bool, window: &mut Window, cx: &App) {
    let before = window.focused(cx);
    let mut first = None;
    loop {
        if back {
            window.focus_prev();
        } else {
            window.focus_next();
        }
        let now = window.focused(cx);
        if now.as_ref().is_some_and(|now| panel.contains(now, window)) {
            return;
        }
        // All the way round without a stop inside the panel.
        if now.is_none() || now == first {
            if let Some(before) = before {
                window.focus(&before);
            }
            return;
        }
        first = first.or(now);
    }
}

/// Tab without a shortcut modifier: `Some(true)` with Shift.
pub(crate) fn tab_direction(stroke: &Keystroke) -> Option<bool> {
    let m = &stroke.modifiers;
    (stroke.key == "tab" && !m.control && !m.alt && !m.platform && !m.function).then_some(m.shift)
}

fn moves_focus(stroke: &Keystroke) -> bool {
    tab_direction(stroke).is_some()
        || matches!(stroke.key.as_str(), "up" | "down" | "left" | "right")
}

/// Space or Return, alone.
pub(crate) fn is_press(stroke: &Keystroke) -> bool {
    matches!(stroke.key.as_str(), "space" | "enter") && !stroke.modifiers.modified()
}

/// Space, alone.
pub(super) fn is_space(stroke: &Keystroke) -> bool {
    stroke.key == "space" && !stroke.modifiers.modified()
}

/// Runs `press` when the element is clicked, or when it has the focus and a
/// key that `keys` accepts goes down. gpui's own keyboard click is left out:
/// it comes when the key goes up, and by then a dialog or a menu may have
/// closed and given the focus to another control.
///
/// Without a `press`, the control is busy or disabled. It may still have the
/// focus, and then the key does nothing: it does not go on to the list behind.
pub(super) fn on_press<E: StatefulInteractiveElement + FluentBuilder>(
    element: E,
    keys: fn(&Keystroke) -> bool,
    press: Option<impl Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
) -> E {
    let press = press.map(Rc::new);
    let click = press.clone();
    element
        .when_some(click, |element, click| {
            element.on_click(move |event, window, cx| {
                if !event.is_keyboard() {
                    click(event, window, cx);
                }
            })
        })
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if keys(&event.keystroke) {
                cx.stop_propagation();
                if let Some(press) = press.as_ref().filter(|_| !event.is_held) {
                    press(&ClickEvent::default(), window, cx);
                }
            }
        })
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Render, TestAppContext, div};

    use super::*;

    /// A panel over a control that is outside of it.
    struct Panel {
        outside: FocusHandle,
        panel: FocusHandle,
        /// Two controls, and whether each can be used.
        inside: [(FocusHandle, bool); 2],
    }

    impl Render for Panel {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let control = |focus: &FocusHandle, usable: bool| {
                div().track_focus(&focus.clone().tab_stop(usable))
            };
            let inside = self.inside.iter();
            div().child(control(&self.outside, true)).child(
                div()
                    .track_focus(&self.panel)
                    .children(inside.map(|(focus, usable)| control(focus, *usable))),
            )
        }
    }

    /// Where the focus is after one Tab from the first control in the panel,
    /// and one with Shift.
    fn after_tab(usable: [bool; 2], cx: &mut TestAppContext) -> [&'static str; 2] {
        let (view, cx) = cx.add_window_view(|_, cx| Panel {
            outside: cx.focus_handle(),
            panel: cx.focus_handle(),
            inside: usable.map(|usable| (cx.focus_handle(), usable)),
        });
        [false, true].map(|back| {
            let (panel, first) =
                view.read_with(cx, |view, _| (view.panel.clone(), view.inside[0].0.clone()));
            cx.update(|window, cx| {
                window.focus(&first);
                cycle_focus(&panel, back, window, cx);
                let view = view.read(cx);
                let [first, second] = view.inside.each_ref().map(|(focus, _)| focus);
                let places = [
                    ("outside", &view.outside),
                    ("first", first),
                    ("second", second),
                ];
                let place = places
                    .into_iter()
                    .find(|(_, focus)| focus.is_focused(window));
                place.map_or("nowhere", |(name, _)| name)
            })
        })
    }

    #[gpui::test]
    fn tab_never_leaves_the_panel(cx: &mut TestAppContext) {
        assert_eq!(after_tab([true, true], cx), ["second", "second"]);
        // One that is disabled is passed, also when it is where Tab begins.
        assert_eq!(after_tab([true, false], cx), ["first", "first"]);
        assert_eq!(after_tab([false, true], cx), ["second", "second"]);
        // With no stop at all the focus stays where it was.
        assert_eq!(after_tab([false, false], cx), ["first", "first"]);
    }

    /// Test windows have no next frame, so this is what happens in it.
    #[gpui::test]
    fn a_focus_that_is_lost_goes_home(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, cx| Panel {
            outside: cx.focus_handle(),
            panel: cx.focus_handle(),
            inside: [(); 2].map(|()| (cx.focus_handle(), true)),
        });
        cx.update(|window, cx| {
            let view = view.read(cx);
            let [home, other] = view.inside.each_ref().map(|(focus, _)| focus.clone());
            let (panel, outside) = (view.panel.clone(), view.outside.clone());
            let gone = cx.focus_handle();
            for (had_it, has_it) in [(&gone, &home), (&outside, &home), (&other, &other)] {
                window.focus(had_it);
                go_home(&panel, &home, window, cx);
                assert_eq!(window.focused(cx).as_ref(), Some(has_it));
            }
        });
    }

    fn key(source: &str) -> Keystroke {
        Keystroke::parse(source).expect("a keystroke")
    }

    #[test]
    fn tab_moves_and_shift_tab_moves_back() {
        assert_eq!(tab_direction(&key("tab")), Some(false));
        assert_eq!(tab_direction(&key("shift-tab")), Some(true));
        // The system's and the browser's Tab shortcuts are not ours.
        assert_eq!(tab_direction(&key("ctrl-tab")), None);
        assert_eq!(tab_direction(&key("a")), None);
    }

    #[test]
    fn only_moving_keys_turn_the_ring_on() {
        for moving in ["tab", "shift-tab", "up", "down", "left", "right"] {
            assert!(moves_focus(&key(moving)), "{moving}");
        }
        for other in ["a", "space", "enter", "escape"] {
            assert!(!moves_focus(&key(other)), "{other}");
        }
    }

    #[test]
    fn space_and_return_press_without_modifiers() {
        assert!(is_press(&key("space")) && is_press(&key("enter")));
        assert!(!is_press(&key("cmd-enter")));
        assert!(is_space(&key("space")) && !is_space(&key("enter")));
    }
}
