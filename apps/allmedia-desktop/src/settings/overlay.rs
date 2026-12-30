//! What a dialog of this window has in common with the others (§5.12): the
//! scrim, the way in and out, and the focus that comes back afterwards. The
//! dialogs of `ui` do the same, but hold only a sentence. The dialog about a
//! crash is laid out with this, too.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Context, DismissEvent, Div, EventEmitter,
    FocusHandle, Stateful, Window, div, ease_out_quint, prelude::*, px, quadratic,
};

use crate::{
    theme::{MS_PANEL_IN, MS_PANEL_OUT, PANEL_RISE, R_LG, ReduceMotion, SP_20, Theme},
    ui::{DIALOG, FocusBack, closing_cover, fade_out, panel},
};

pub(crate) struct Overlay {
    /// Holds the focus of everything in the panel.
    panel: FocusHandle,
    back: FocusBack,
    closing: bool,
}

impl Overlay {
    /// Moves the focus to `first`, which is in the panel.
    pub(crate) fn open(first: &FocusHandle, window: &mut Window, cx: &mut App) -> Self {
        Self {
            panel: cx.focus_handle(),
            back: FocusBack::take(first, window, cx),
            closing: false,
        }
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing
    }

    pub(crate) fn panel(&self) -> &FocusHandle {
        &self.panel
    }

    /// Gives the focus back and, once the panel has faded out, has its view
    /// emit [`DismissEvent`].
    pub(crate) fn close<T>(&mut self, window: &mut Window, cx: &mut Context<T>)
    where
        T: EventEmitter<DismissEvent>,
    {
        if std::mem::replace(&mut self.closing, true) {
            return;
        }
        self.back.give_back(window);
        fade_out(&self.panel, &self.back, window, cx);
    }

    /// The panel, to be filled and given its keys.
    pub(crate) fn surface(&self, width: f32, t: &Theme) -> Stateful<Div> {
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
    pub(crate) fn draw(&self, panel: Stateful<Div>, cx: &App) -> AnyElement {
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
                .child(closing_cover())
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

#[cfg(test)]
mod tests {
    use gpui::{Entity, Render, TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::{
        testing::double_click,
        theme::DIALOG_W,
        ui::{Button, keyboard_root},
    };

    /// A panel with one button, which closes it.
    struct Panel {
        close: FocusHandle,
        overlay: Overlay,
    }

    impl EventEmitter<DismissEvent> for Panel {}

    impl Render for Panel {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let t = Theme::of(cx);
            let close = Button::new("close", "Close")
                .focus_handle(&self.close)
                .on_press(cx.listener(|panel, _, window, cx| panel.overlay.close(window, cx)));
            let panel = self
                .overlay
                .surface(DIALOG_W, &t)
                .child(div().debug_selector(|| "close".into()).child(close));
            self.overlay.draw(panel, cx)
        }
    }

    /// The control that had the focus before, and the panel over it.
    struct Host {
        root: FocusHandle,
        behind: FocusHandle,
        panel: Option<Entity<Panel>>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            keyboard_root(div().size_full(), &self.root)
                .child(div().size_full().track_focus(&self.behind))
                .children(self.panel.clone())
        }
    }

    /// Whether there is a panel, and whether what is behind it has the focus.
    fn state(host: &Entity<Host>, cx: &mut VisualTestContext) -> (bool, bool) {
        cx.update(|window, cx| {
            let host = host.read(cx);
            (host.panel.is_some(), host.behind.is_focused(window))
        })
    }

    #[gpui::test]
    fn a_double_click_and_tab_leave_the_focus_where_it_was(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Theme::dark());
            cx.set_global(ReduceMotion(false));
        });
        let (host, cx) = cx.add_window_view(|window, cx| {
            let behind = cx.focus_handle();
            window.focus(&behind);
            let close = cx.focus_handle();
            let panel = cx.new(|cx| Panel {
                overlay: Overlay::open(&close, window, cx),
                close,
            });
            cx.subscribe(&panel, |host: &mut Host, _, _: &DismissEvent, cx| {
                host.panel = None;
                cx.notify();
            })
            .detach();
            Host {
                root: cx.focus_handle(),
                behind,
                panel: Some(panel),
            }
        });
        cx.simulate_resize(size(px(1120.), px(720.)));
        assert_eq!(state(&host, cx), (true, false));
        let at = cx.debug_bounds("close").unwrap().center();
        double_click(at, cx);
        // The panel can still be seen.
        assert_eq!(state(&host, cx), (true, true));
        // The button in it is the only stop there is.
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&host, cx), (true, false));
        let fade = Duration::from_millis(MS_PANEL_OUT);
        cx.executor().advance_clock(fade);
        cx.run_until_parked();
        assert_eq!(state(&host, cx), (false, true));
    }
}
