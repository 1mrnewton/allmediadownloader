//! The view while the app goes on without its window, and what the tray asks
//! of it. The view stays when the window goes, so the list, the selection and
//! the details are as they were when there is a window again. What it hears
//! from its window comes from the next one then.

use allmedia_core::settings::OnClose;
use allmedia_tray::TrayState;
use gpui::{Context, Entity, FocusHandle, Focusable, Subscription, Window};

use super::MainView;
use crate::{clipboard::Watcher, tray, ui::Toast};

/// What the view follows of its window.
pub(super) fn hear(
    copied: &Entity<Watcher>,
    nav_focus: &FocusHandle,
    list_focus: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<MainView>,
) -> [Subscription; 3] {
    let copied = copied.clone();
    [
        // The selection marker is neutral while another window is in front,
        // and something may have been copied there.
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                copied.update(cx, Watcher::look);
            }
            cx.notify();
        }),
        // gpui tells of the focus while it draws, and does not draw what
        // changes then. So the filters are made ready for the next time when
        // they are left, and the list waits for the end of the drawing.
        cx.on_blur(nav_focus, window, |this, _, _| this.nav_at = this.filter),
        cx.on_focus(list_focus, window, |_, window, cx| {
            cx.defer_in(window, |this, window, cx| this.list_focused(window, cx));
        }),
    ]
}

impl MainView {
    // ---- the window ---------------------------------------------------------

    /// The window is about to go, and the app goes on. An open menu, question
    /// or sheet goes with it, as Escape would close it: nothing is removed,
    /// and what waits for its quality waits on. Returns what the keyboard was
    /// on, for the next window, if nothing covered it.
    pub(crate) fn leave_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        let is_covered = self.row_menu.is_some()
            || self.asking.is_some()
            || self.crashed.is_some()
            || self.choosing.is_open();
        let on = window.focused(cx).filter(|_| !is_covered);
        self.window = None;
        self.row_menu = None;
        self.asking = None;
        self.crashed = None;
        self.leave_sheets(cx);
        // Files that hang over the window are let go somewhere else. gpui
        // would hand them to the next window, in place of those that are
        // dragged over that.
        self.dragged.clear();
        cx.stop_active_drag(window);
        self.toasts.update(cx, |toasts, cx| toasts.let_go(cx));
        cx.notify();
        on
    }

    /// The view is in this window from now on.
    pub(crate) fn enter_window(
        &mut self,
        on: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.window = Some(window.window_handle());
        self._window = hear(&self.copied, &self.nav_focus, &self.list_focus, window, cx);
        self.toasts
            .update(cx, |toasts, cx| toasts.enter(window, cx));
        self.pane.enter(window, cx);
        self.refresh_details(cx);
        self.ask_for_pieces(cx);
        let on = on.filter(|on| self.can_have_keyboard(on, cx)).cloned();
        window.focus(&on.unwrap_or_else(|| {
            if self.order().is_empty() {
                self.input.focus_handle(cx)
            } else {
                self.list_focus.clone()
            }
        }));
        cx.notify();
    }

    /// Whether what has this focus is the view's own, and drawn now. Most
    /// buttons have theirs from the window they are in, and it goes with it.
    fn can_have_keyboard(&self, on: &FocusHandle, cx: &Context<Self>) -> bool {
        *on == self.nav_focus
            || *on == self.input.focus_handle(cx)
            || (*on == self.list_focus && !self.order().is_empty())
            || (self.pane.is_open()
                && (*on == self.pane.focus || self.pane.view.read(cx).has_stop(on)))
            || (*on == self.choosing.banner_button && self.waiting_banner().is_some())
    }

    pub(crate) fn show_toast(&mut self, toast: Toast, cx: &mut Context<Self>) {
        self.toasts.update(cx, |toasts, cx| toasts.show(toast, cx));
    }

    // ---- the tray -----------------------------------------------------------

    /// What the tray says now.
    pub(crate) fn tray_state(&self) -> TrayState {
        tray::state(self.list.rows(), self.list.speed_limit())
    }

    /// Whether the app goes on when its window is closed: the user wants it
    /// to, and there is something to go on with.
    pub(crate) fn goes_on(&self) -> bool {
        self.settings.on_close == OnClose::KeepRunning && tray::has_work(self.list.rows())
    }

    pub(crate) fn pause_all(&mut self, cx: &mut Context<Self>) {
        self.run(cx, async |core| core.pause_all().await);
    }

    pub(crate) fn resume_all(&mut self, cx: &mut Context<Self>) {
        self.run(cx, async |core| core.resume_all().await);
    }

    /// Sets the speed limit, in bytes per second. 0 is none.
    pub(crate) fn limit_speed(&mut self, limit: u64, cx: &mut Context<Self>) {
        self.run(cx, async move |core| core.set_speed_limit(limit).await);
    }
}
