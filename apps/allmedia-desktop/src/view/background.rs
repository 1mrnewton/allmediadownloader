//! The view while the app goes on without its window, and what the tray asks
//! of it. The view stays when the window goes, so the list, the selection and
//! the details are as they were when there is a window again. What it hears
//! from its window comes from the next one then.

use allmedia_core::settings::OnClose;
use allmedia_tray::TrayState;
use gpui::{App, Context, Entity, FocusHandle, Focusable, Subscription, Window};

use super::MainView;
use crate::{clipboard::Watcher, notices, tray, ui::Toast, updates::Newer};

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

    /// Whether a sheet or a dialog is over the window and has the keyboard.
    /// Each kind that there is counts here, and is let go of in
    /// [`Self::leave_window`].
    pub(super) fn has_panel(&self, cx: &App) -> bool {
        self.asking.is_some()
            || self.crashed.is_some()
            || self.linking.is_some()
            || self.limiting.is_some()
            || self.choosing.is_open()
            || self.asks_for_cookies(cx)
            || notices::dialog(cx).is_some()
    }

    /// The window is about to go, and the app goes on. An open menu, question
    /// or sheet goes with it, as Escape would close it: nothing is removed,
    /// and what waits for its quality waits on. Returns what the keyboard was
    /// on, for the next window, if nothing covered it.
    ///
    /// This is the one place that lets go of what belongs to a window. It
    /// names every field of the view, so a new one does not compile before it
    /// is on one of the two lists. What was asked in a window, listens to it
    /// or waits for it in `spawn_in` goes: its answer can't come any more, and
    /// whoever goes by "is it open" would wait for ever.
    pub(crate) fn leave_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        let is_covered = self.row_menu.is_some() || self.has_panel(cx);
        let on = window.focused(cx).filter(|_| !is_covered);
        // First, for it still asks the rest of the view.
        self.leave_sheets(cx);
        notices::leave_window(cx);
        let Self {
            // It goes with the window.
            window: shown_in,
            row_menu,
            asking,
            crashed,
            linking,
            limiting,
            asking_pieces,
            logins,
            dragged,
            toasts,
            pane,
            // Done above.
            choosing: _,
            // This hears from the next window: see `enter_window`.
            _window: _,

            // It is the app's, and goes on without a window.
            core: _,
            font: _,
            settings: _,
            downloads: _,
            folder: _,
            folder_name: _,
            conditions: _,
            has_ffmpeg: _,
            list: _,
            speeds: _,
            today: _,
            watched: _,
            copied: _,
            offered: _,
            newer: _,
            pictures: _,
            _events: _,
            _sampler: _,
            _subscriptions: _,
            // What it asks goes on too, and the answer needs no window.
            adding: _,
            pick_path: _,
            picking: _,
            pick_files: _,
            picking_files: _,
            open_page: _,
            #[cfg(test)]
                drags: _,
            // The next window is to be as this one was.
            input: _,
            not_a_link: _,
            filter: _,
            nav_at: _,
            selection: _,
            presses: _,
            scroll: _,
            scrollbar: _,
            root_focus: _,
            nav_focus: _,
            list_focus: _,
            // Made anew with its first frame, or drawn only in a window.
            visible: _,
            columns: _,
            offers: _,
            more_places: _,
            menus: _,
            content: _,
            stage: _,
            motion: _,
            #[cfg(test)]
                rows_drawn: _,
        } = self;
        *shown_in = None;
        *row_menu = None;
        *asking = None;
        *crashed = None;
        *linking = None;
        *limiting = None;
        // It can be waiting for a frame of this window.
        *asking_pieces = None;
        logins.leave_window(cx);
        // The rest of the pane hears from the next window, as it is.
        pane.lists.leave();
        // Files that hang over the window are let go somewhere else. gpui
        // would hand them to the next window, in place of those that are
        // dragged over that.
        dragged.clear();
        cx.stop_active_drag(window);
        toasts.update(cx, |toasts, cx| toasts.let_go(cx));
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

    /// There is a newer version of the app, or none to tell of any more.
    pub(crate) fn set_newer(&mut self, newer: Option<Newer>, cx: &mut Context<Self>) {
        if self.newer != newer {
            self.newer = newer;
            cx.notify();
        }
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
        self.user_has_more(cx);
        self.run(cx, async |core| core.resume_all().await);
    }

    /// Sets the speed limit, in bytes per second. 0 is none.
    pub(crate) fn limit_speed(&mut self, limit: u64, cx: &mut Context<Self>) {
        self.run(cx, async move |core| core.set_speed_limit(limit).await);
    }
}
