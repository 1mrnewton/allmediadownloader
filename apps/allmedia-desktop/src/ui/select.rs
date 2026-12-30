//! The select (§5.8): a secondary button that shows the current value and
//! opens a menu of the others.

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    Keystroke, Render, SharedString, Subscription, Window, div, prelude::*, px,
};

use super::{
    focus::{control_focus, is_press, on_press, ring},
    mark,
    menu::{Menu, MenuItem, menu_below},
    tooltip::cut_text,
};
use crate::theme::{
    BORDER, CONTROL_MD, R_MD, Ring, SELECT_MIN_W, SP_8, SP_12, TEXT_MD_STRONG, TextExt, Theme,
};

/// The user has chosen another value: its place among the options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selected(pub(crate) usize);

/// One value out of a list. It keeps the value and emits [`Selected`].
/// Without any options there is nothing to open, and it is disabled.
pub(crate) struct Select {
    options: Vec<SharedString>,
    /// May be none of the options: a saved value that is no longer offered.
    /// The button is then blank until another one is chosen.
    chosen: usize,
    disabled: bool,
    focus: FocusHandle,
    menu: Option<(Entity<Menu>, Subscription)>,
}

impl EventEmitter<Selected> for Select {}

impl Focusable for Select {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Select {
    pub(crate) fn new(
        options: impl IntoIterator<Item = impl Into<SharedString>>,
        chosen: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            options: options.into_iter().map(Into::into).collect(),
            chosen,
            disabled: false,
            focus: cx.focus_handle(),
            menu: None,
        }
    }

    pub(crate) fn chosen(&self) -> usize {
        self.chosen
    }

    /// Shows these options and this value, whatever was chosen. Nothing is
    /// emitted.
    pub(crate) fn show(
        &mut self,
        options: Vec<SharedString>,
        chosen: usize,
        cx: &mut Context<Self>,
    ) {
        if (&self.options, self.chosen) != (&options, chosen) {
            (self.options, self.chosen) = (options, chosen);
            cx.notify();
        }
    }

    #[allow(dead_code)] // No window has one that can't be used yet.
    pub(crate) fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        self.disabled = disabled;
        cx.notify();
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self
            .options
            .iter()
            .enumerate()
            .map(|(ix, option)| {
                let select = cx.weak_entity();
                MenuItem::new(option.clone())
                    .checked(ix == self.chosen)
                    .on_choose(move |_, cx| {
                        // The select may be gone by the time this runs.
                        let _ = select.update(cx, |select, cx| select.choose(ix, cx));
                    })
                    .into()
            })
            .collect();
        let menu = Menu::open_on(entries, Some(self.chosen), window, cx);
        let closed = cx.subscribe(&menu, |select, _, _: &DismissEvent, cx| {
            select.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, closed));
        cx.notify();
    }

    fn choose(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix != self.chosen {
            self.chosen = ix;
            cx.emit(Selected(ix));
            cx.notify();
        }
    }
}

/// Space, Return or Down, alone.
fn opens(stroke: &Keystroke) -> bool {
    is_press(stroke) || (stroke.key == "down" && !stroke.modifiers.modified())
}

impl Render for Select {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let enabled = !self.disabled && !self.options.is_empty();
        let (hover, pressed, strong) = (t.fill_hover, t.fill_pressed, t.border_strong);
        let focus = control_focus(
            &"select".into(),
            Some(self.focus.clone()),
            enabled,
            window,
            cx,
        );
        let (edge, label, chevron) = if enabled {
            (t.border_control, t.text_primary, t.text_secondary)
        } else {
            (t.border_hairline, t.text_disabled, t.text_disabled)
        };
        let button = div()
            .id("select")
            .track_focus(&focus)
            .relative()
            .flex()
            .items_center()
            .gap(px(SP_8))
            .h(px(CONTROL_MD))
            .min_w(px(SELECT_MIN_W))
            .px(px(SP_12))
            .rounded(px(R_MD))
            .border(px(BORDER))
            .border_color(edge)
            .text(TEXT_MD_STRONG)
            .text_color(label)
            .child(
                cut_text(
                    "value",
                    self.options.get(self.chosen).cloned().unwrap_or_default(),
                    1,
                )
                .flex_grow(),
            )
            .child(mark("chevron-down", chevron))
            .when(enabled, |button| {
                button
                    .hover(move |s| s.bg(hover).border_color(strong))
                    .active(move |s| s.bg(pressed).border_color(strong))
            })
            .children(ring(&focus, Ring::Outside, R_MD, BORDER, window, cx));
        let press = enabled.then(|| cx.listener(|select, _, window, cx| select.open(window, cx)));
        let button = on_press(button, opens, press);
        // The menu is placed by the outside of the button, border included.
        div()
            .relative()
            .max_w_full()
            .child(button)
            .children(self.menu.as_ref().map(|(menu, _)| menu_below(menu)))
    }
}
