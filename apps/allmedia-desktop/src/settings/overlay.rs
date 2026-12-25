//! What a dialog of this window has in common with the others (§5.12): the
//! scrim, the way in and out, and the focus that comes back afterwards. The
//! dialogs of `ui` do the same, but hold only a sentence.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Context, DismissEvent, Div, EventEmitter,
    FocusHandle, Stateful, Window, div, ease_out_quint, prelude::*, px, quadratic,
};

use super::parts::panel;
use crate::{
    theme::{MS_PANEL_IN, MS_PANEL_OUT, PANEL_RISE, R_LG, ReduceMotion, SP_20, Theme},
    ui::DIALOG,
};

pub(super) struct Overlay {
    /// Holds the focus of everything in the panel.
    panel: FocusHandle,
    back: Option<FocusHandle>,
    closing: bool,
}

impl Overlay {
    /// Moves the focus to `first`, which is in the panel.
    pub(super) fn open(first: &FocusHandle, window: &mut Window, cx: &mut App) -> Self {
        let back = window.focused(cx);
        // When a mouse press opens it, the element under the pointer would
        // take the focus back.
        window.prevent_default();
        window.focus(first);
        Self {
            panel: cx.focus_handle(),
            back,
            closing: false,
        }
    }

    pub(super) fn is_closing(&self) -> bool {
        self.closing
    }

    pub(super) fn panel(&self) -> &FocusHandle {
        &self.panel
    }

    /// Gives the focus back and, once the panel has faded out, has its view
    /// emit [`DismissEvent`].
    pub(super) fn close<T>(&mut self, window: &mut Window, cx: &mut Context<T>)
    where
        T: EventEmitter<DismissEvent>,
    {
        if std::mem::replace(&mut self.closing, true) {
            return;
        }
        match self.back.take() {
            Some(back) => window.focus(&back),
            None => window.blur(),
        }
        if ReduceMotion::is_on(cx) {
            cx.emit(DismissEvent);
            return;
        }
        cx.spawn(async move |this, cx| {
            let fade = Duration::from_millis(MS_PANEL_OUT);
            cx.background_executor().timer(fade).await;
            // The window may be gone by now.
            let _ = this.update(cx, |_, cx| cx.emit(DismissEvent));
        })
        .detach();
        cx.notify();
    }

    /// The panel, to be filled and given its keys.
    pub(super) fn surface(&self, width: f32, t: &Theme) -> Stateful<Div> {
        panel(R_LG, t)
            .id("panel")
            .debug_selector(|| "panel".into())
            .track_focus(&self.panel)
            .key_context(DIALOG)
            .relative()
            .flex()
            .flex_col()
            .w(px(width))
            .p(px(SP_20))
    }

    /// The panel over the scrim, which takes every press. A press on it does
    /// nothing.
    pub(super) fn draw(&self, panel: Stateful<Div>, cx: &App) -> AnyElement {
        let scrim = div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(Theme::of(cx).scrim);
        if ReduceMotion::is_on(cx) {
            return scrim.child(panel).into_any_element();
        }
        if self.closing {
            let fade = Animation::new(Duration::from_millis(MS_PANEL_OUT)).with_easing(quadratic);
            return scrim
                .child(panel)
                .with_animation("out", fade, |all, gone| all.opacity(1. - gone))
                .into_any_element();
        }
        let rise = Animation::new(Duration::from_millis(MS_PANEL_IN)).with_easing(ease_out_quint());
        scrim
            .child(panel.with_animation("rise", rise.clone(), |panel, shown| {
                panel.top(px(PANEL_RISE * (1. - shown)))
            }))
            .with_animation("in", rise, |all, shown| all.opacity(shown))
            .into_any_element()
    }
}
