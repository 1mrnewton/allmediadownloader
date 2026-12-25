//! A select for a cell of a table: as wide as its column, and its menu can
//! stay open while things are ticked in it. [`crate::ui::Select`] has a
//! least width and closes with the first choice.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, App, Bounds, Context, Corner, Div, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, MouseDownEvent, Pixels, Render, SharedString, Window, anchored,
    canvas, deferred, div, point, prelude::*, px,
};

use super::parts::{MENU, floating, is_keyboard_nav, is_press, shows_ring};
use crate::{
    theme::{
        BORDER, CONTROL_MD, MENU_GUTTER, MENU_ITEM_H, MENU_MAX_W, MENU_MIN_W, R_LG, R_MD, Ring,
        SP_4, SP_8, SP_12, TEXT_MD, TEXT_MD_STRONG, TextExt, Theme, focus_ring,
    },
    ui::{cut_text, mark},
};

/// A line of the menu was chosen: its place among the lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Picked(pub(super) usize);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Line {
    Item {
        label: SharedString,
        ticked: bool,
        /// Choosing it leaves the menu open.
        stays: bool,
    },
    Separator,
}

impl Line {
    fn is_item(&self) -> bool {
        matches!(self, Self::Item { .. })
    }

    fn height(&self) -> f32 {
        match self {
            Self::Item { .. } => MENU_ITEM_H,
            Self::Separator => SP_4 + BORDER + SP_4,
        }
    }
}

struct Open {
    focus: FocusHandle,
    highlight: Option<usize>,
}

/// Shows a value and opens a menu. It keeps neither: it emits [`Picked`], and
/// its owner answers with [`Pick::set`].
pub(super) struct Pick {
    /// For the tests to find it.
    name: SharedString,
    label: SharedString,
    lines: Vec<Line>,
    disabled: bool,
    focus: FocusHandle,
    open: Option<Open>,
    /// Where the button was drawn last.
    at: Rc<Cell<Bounds<Pixels>>>,
}

impl EventEmitter<Picked> for Pick {}

impl Focusable for Pick {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Pick {
    pub(super) fn new(name: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            name: name.into(),
            label: SharedString::default(),
            lines: Vec::new(),
            disabled: false,
            focus: cx.focus_handle(),
            open: None,
            at: Rc::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn set(&mut self, label: SharedString, lines: Vec<Line>, cx: &mut Context<Self>) {
        self.label = label;
        self.lines = lines;
        cx.notify();
    }

    pub(super) fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if self.disabled != disabled {
            self.disabled = disabled;
            cx.notify();
        }
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ticked = |line: &Line| matches!(line, Line::Item { ticked: true, .. });
        let first = self.lines.iter().position(ticked);
        let focus = cx.focus_handle();
        // A press on the button would take the focus to it.
        window.prevent_default();
        window.focus(&focus);
        self.open = Some(Open {
            focus,
            // With the mouse the pointer says what is highlighted.
            highlight: first.or(Some(0)).filter(|_| is_keyboard_nav(cx)),
        });
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.open.take() {
            if open.focus.is_focused(window) {
                window.focus(&self.focus);
            }
            cx.notify();
        }
    }

    fn choose(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Line::Item { stays, .. }) = self.lines.get(ix) else {
            return;
        };
        if !stays {
            self.close(window, cx);
        }
        cx.emit(Picked(ix));
    }

    fn on_button_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if is_press(stroke) || (stroke.key == "down" && !stroke.modifiers.modified()) {
            cx.stop_propagation();
            if !event.is_held {
                self.open(window, cx);
            }
        }
    }

    /// An open menu holds the keyboard: no key gets past it.
    fn on_menu_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let Some(open) = &mut self.open else {
            return;
        };
        let stroke = &event.keystroke;
        if stroke.modifiers.modified() {
            return;
        }
        match stroke.key.as_str() {
            "up" => open.highlight = step(&self.lines, open.highlight, false),
            "down" => open.highlight = step(&self.lines, open.highlight, true),
            "escape" | "left" => return self.close(window, cx),
            // The press that opened the menu may still be held.
            "enter" | "space" if event.is_held => {}
            "enter" | "space" => {
                if let Some(ix) = open.highlight {
                    self.choose(ix, window, cx);
                }
            }
            key => {
                if let Some(found) = begins_with(&self.lines, open.highlight, key) {
                    open.highlight = Some(found);
                }
            }
        }
        cx.notify();
    }

    /// The menu, under its button or over it, whichever has the room.
    fn menu(&self, open: &Open, t: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let height: f32 = self.lines.iter().map(Line::height).sum::<f32>() + 2. * (SP_4 + BORDER);
        let (button, view) = (self.at.get(), window.viewport_size());
        let below = button.bottom() + px(SP_4);
        let has_room = below + px(height) <= view.height || button.top() < px(height + SP_4);
        let (corner, y) = if has_room {
            (Corner::TopLeft, below)
        } else {
            (Corner::BottomLeft, button.top() - px(SP_4))
        };
        let mut lines = Vec::new();
        for (ix, line) in self.lines.iter().enumerate() {
            lines.push(match line {
                Line::Item { label, ticked, .. } => self
                    .item(ix, label, *ticked, open.highlight == Some(ix), t, cx)
                    .into_any_element(),
                Line::Separator => div()
                    .flex_none()
                    .h(px(BORDER))
                    .my(px(SP_4))
                    .mx(px(SP_8))
                    .bg(t.border_hairline)
                    .into_any_element(),
            });
        }
        let name = self.name.clone();
        let menu = floating(R_LG, t)
            .id("menu")
            .debug_selector(move || format!("{name} menu"))
            // The presses on the menu are not presses outside of it.
            .occlude()
            .track_focus(&open.focus)
            .key_context(MENU)
            .on_key_down(cx.listener(Self::on_menu_key))
            .flex()
            .flex_col()
            .min_w(px(MENU_MIN_W))
            .max_w(px(MENU_MAX_W))
            .p(px(SP_4))
            .children(lines);
        // Takes every press outside the menu, which closes the menu and does
        // nothing else.
        let behind = div()
            .w(view.width)
            .h(view.height)
            .occlude()
            .on_any_mouse_down(cx.listener(|pick, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                window.prevent_default();
                pick.close(window, cx);
            }));
        let edges = px(SP_4);
        div()
            .absolute()
            .child(deferred(
                anchored().position(point(px(0.), px(0.))).child(behind),
            ))
            .child(
                deferred(
                    anchored()
                        .anchor(corner)
                        .position(point(button.left(), y))
                        .snap_to_window_with_margin(edges)
                        .child(menu),
                )
                .with_priority(1),
            )
            .into_any_element()
    }

    fn item(
        &self,
        ix: usize,
        label: &SharedString,
        ticked: bool,
        marked: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let pressed = t.fill_pressed;
        div()
            .id(ix)
            .debug_selector({
                let label = label.clone();
                move || format!("item {label}")
            })
            .flex()
            .flex_none()
            .items_center()
            .h(px(MENU_ITEM_H))
            .px(px(SP_8))
            .rounded(px(R_MD))
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .when(marked, |item| item.bg(t.fill_hover))
            .active(move |s| s.bg(pressed))
            .on_mouse_move(cx.listener(move |pick, _, _, cx| {
                if let Some(open) = &mut pick.open
                    && open.highlight != Some(ix)
                {
                    open.highlight = Some(ix);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |pick, _, window, cx| pick.choose(ix, window, cx)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(MENU_GUTTER))
                    .when(ticked, |gutter| {
                        gutter.child(mark("mark-done", t.text_primary))
                    }),
            )
            .child(cut_text("label", label.clone(), 1).flex_grow())
    }

    /// The button, which looks like that of [`crate::ui::Select`].
    fn button(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (hover, pressed, strong) = (t.fill_hover, t.fill_pressed, t.border_strong);
        let enabled = !self.disabled;
        let (edge, ink, chevron) = if enabled {
            (t.border_control, t.text_primary, t.text_secondary)
        } else {
            (t.border_hairline, t.text_disabled, t.text_disabled)
        };
        let ringed = enabled && shows_ring(&self.focus, window, cx);
        let (at, name) = (self.at.clone(), self.name.clone());
        div()
            .id("pick")
            .debug_selector(move || name.to_string())
            .track_focus(&self.focus.clone().tab_stop(enabled))
            .relative()
            .flex()
            .items_center()
            .gap(px(SP_8))
            .w_full()
            .h(px(CONTROL_MD))
            .px(px(SP_12))
            .rounded(px(R_MD))
            .border(px(BORDER))
            .border_color(edge)
            .text(TEXT_MD_STRONG)
            .text_color(ink)
            .child(cut_text("value", self.label.clone(), 1).flex_1())
            .child(mark("chevron-down", chevron))
            .when(enabled, |button| {
                button
                    .hover(move |s| s.bg(hover).border_color(strong))
                    .active(move |s| s.bg(pressed).border_color(strong))
                    .on_key_down(cx.listener(Self::on_button_key))
                    .on_click(cx.listener(|pick, event: &gpui::ClickEvent, window, cx| {
                        // The keys are heard above, when they go down.
                        if !event.is_keyboard() {
                            pick.open(window, cx);
                        }
                    }))
            })
            .child(measure(at))
            .when(ringed, |button| {
                button.child(focus_ring(Ring::Outside, R_MD, cx).m(px(-BORDER)))
            })
    }
}

/// An unseen child that notes where its parent is, border and all.
fn measure(at: Rc<Cell<Bounds<Pixels>>>) -> Div {
    div()
        .absolute()
        .inset(px(-BORDER))
        .child(canvas(move |bounds, _, _| at.set(bounds), |_, (), _, _| ()).size_full())
}

/// The next item, round the end.
fn step(lines: &[Line], from: Option<usize>, forward: bool) -> Option<usize> {
    let count = lines.len();
    let from = from.unwrap_or(if forward { count.wrapping_sub(1) } else { 0 });
    (1..=count)
        .map(|on| {
            if forward {
                (from + on) % count
            } else {
                (from + count - on) % count
            }
        })
        .find(|ix| lines[*ix].is_item())
}

/// The next item whose name begins with what the key types.
fn begins_with(lines: &[Line], from: Option<usize>, key: &str) -> Option<usize> {
    let count = lines.len();
    let after = from.map_or(0, |from| from + 1);
    (0..count)
        .map(|on| (after + on) % count)
        .find(|ix| match &lines[*ix] {
            Line::Item { label, .. } => label.to_lowercase().starts_with(key),
            Line::Separator => false,
        })
}

impl Render for Pick {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let menu = self
            .open
            .as_ref()
            .map(|open| self.menu(open, &t, window, cx));
        div()
            .relative()
            .w_full()
            .child(self.button(&t, window, cx))
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(names: &[&'static str]) -> Vec<Line> {
        names
            .iter()
            .map(|name| match *name {
                "-" => Line::Separator,
                name => Line::Item {
                    label: name.into(),
                    ticked: false,
                    stays: false,
                },
            })
            .collect()
    }

    #[test]
    fn the_arrows_pass_separators_and_go_round() {
        let menu = lines(&["Every day", "-", "Mon", "Tue"]);
        assert_eq!(step(&menu, None, true), Some(0));
        assert_eq!(step(&menu, Some(0), true), Some(2));
        assert_eq!(step(&menu, Some(3), true), Some(0));
        assert_eq!(step(&menu, Some(2), false), Some(0));
        assert_eq!(step(&menu, Some(0), false), Some(3));
        assert_eq!(step(&menu, None, false), Some(3));
        assert_eq!(step(&[], None, true), None);
    }

    #[test]
    fn a_letter_goes_on_through_the_names() {
        let menu = lines(&["Sat", "-", "Mon", "Sun"]);
        assert_eq!(begins_with(&menu, None, "s"), Some(0));
        assert_eq!(begins_with(&menu, Some(0), "s"), Some(3));
        assert_eq!(begins_with(&menu, Some(3), "s"), Some(0));
        assert_eq!(begins_with(&menu, Some(3), "x"), None);
    }
}
