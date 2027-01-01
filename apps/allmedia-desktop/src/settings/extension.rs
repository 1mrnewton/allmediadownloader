//! The row about the browser's extension (§5.13, Browser): one line for each
//! browser that is here. What is known of them, and the steps to set one up,
//! are in `browsers`.

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, Subscription, Window, div, prelude::*, px,
};

use super::{
    values::Row,
    view::{Over, SettingsView},
};
use crate::{
    browsers::{
        Browser, Found, List, NotUndone, Panel, Setup, Standing,
        words::{self, Wanted},
    },
    theme::{CONTROL_MD, SHEET_LABEL_W, SP_12, TEXT_MD, TextExt, Theme},
    ui::{Button, ButtonKind, ButtonSize, cut_text},
};

pub(super) struct ExtensionRow {
    list: Entity<List>,
    /// The button of each line, whatever it says. So the focus stays on the
    /// line when that changes.
    buttons: [FocusHandle; Browser::ALL.len()],
    _changes: [Subscription; 2],
}

impl ExtensionRow {
    pub(super) fn new(setup: Setup, cx: &mut Context<SettingsView>) -> Self {
        let list = cx.new(|cx| List::new(setup, cx));
        Self {
            _changes: [
                cx.observe(&list, |_, _, cx| cx.notify()),
                cx.subscribe(&list, |view, _, NotUndone { browser, why }, cx| {
                    let why = words::failure(why, Wanted::Undo, *browser);
                    view.set_refusal(Row::Extension, why, cx);
                }),
            ],
            list,
            buttons: Browser::ALL.map(|_| cx.focus_handle()),
        }
    }

    fn button(&self, browser: Browser) -> Option<&FocusHandle> {
        let ix = Browser::ALL.iter().position(|one| *one == browser)?;
        self.buttons.get(ix)
    }
}

impl SettingsView {
    /// Shows the steps for one browser.
    fn set_up(&mut self, found: Found, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.extension.as_ref().filter(|_| self.over.is_none()) else {
            return;
        };
        let (list, held) = (row.list.clone(), self.return_held.clone());
        self.clear_refusal(Row::Extension, cx);
        let panel = cx.new(|cx| Panel::open(list, found, held, window, cx));
        self.show_over(&panel, Over::Browser(panel.clone()), Vec::new(), cx);
    }

    fn disconnect(&mut self, browser: Browser, cx: &mut Context<Self>) {
        let Some(row) = &self.extension else {
            return;
        };
        let done = (row.list).update(cx, |list, cx| list.disconnect(browser, cx));
        self.clear_refusal(Row::Extension, cx);
        cx.spawn(async move |view, cx| {
            if let Err(failure) = done.await {
                let why = words::failure(&failure, Wanted::Disconnect, browser);
                // The window may be gone by now.
                let _ = view.update(cx, |view, cx| view.set_refusal(Row::Extension, why, cx));
            }
        })
        .detach();
    }

    // ---- drawing ----------------------------------------------------------------

    /// The browsers, one on a line. Nothing until it is known which there are.
    pub(super) fn browsers(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let lines = div().flex().flex_col().w_full().min_h(px(CONTROL_MD));
        let Some(row) = &self.extension else {
            return lines.into_any_element();
        };
        let list = row.list.read(cx);
        let found = list.found().map(<[_]>::to_vec);
        if found.as_ref().is_some_and(Vec::is_empty) {
            let none = div()
                .debug_selector(|| "no browser".into())
                .text(TEXT_MD)
                .text_color(t.text_tertiary)
                .child(words::NO_BROWSER);
            return lines.justify_center().child(none).into_any_element();
        }
        let today = list.today();
        let about: Vec<_> = found
            .into_iter()
            .flatten()
            .map(|found| {
                let browser = found.browser;
                (found, list.standing(browser), list.is_working(browser))
            })
            .collect();
        lines
            .children(about.into_iter().map(|(found, standing, is_working)| {
                let browser = found.browser;
                let button = if standing == Standing::Connected {
                    Button::new(browser.name(), words::DISCONNECT)
                        .kind(ButtonKind::Quiet)
                        .on_press(cx.listener(move |view, click: &ClickEvent, _, cx| {
                            // The second half of a double click would meet
                            // what the first one has left here.
                            if click.click_count() < 2 {
                                view.disconnect(browser, cx);
                            }
                        }))
                } else {
                    Button::new(browser.name(), words::SET_UP).on_press(cx.listener(
                        move |view, click: &ClickEvent, window, cx| {
                            if click.click_count() < 2 {
                                view.set_up(found, window, cx);
                            }
                        },
                    ))
                };
                let button = button.size(ButtonSize::Small).disabled(is_working);
                let button = match row.button(browser) {
                    Some(focus) => button.focus_handle(focus),
                    None => button,
                };
                div()
                    .debug_selector(move || format!("browser {}", browser.name()))
                    .flex()
                    .items_center()
                    .h(px(CONTROL_MD))
                    .gap(px(SP_12))
                    .text(TEXT_MD)
                    .child(
                        div()
                            .flex_none()
                            .w(px(SHEET_LABEL_W))
                            .text_color(t.text_primary)
                            .child(browser.name()),
                    )
                    .child(
                        cut_text("standing", words::standing(standing, today), 1)
                            .text_color(t.text_secondary),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(move || format!("set up {}", browser.name()))
                            .child(button),
                    )
            }))
            .into_any_element()
    }

    /// The lines as they are read: a browser, what is known of it, and what
    /// its button says. `None` while nobody knows which there are.
    #[cfg(test)]
    pub(crate) fn browser_lines(&self, cx: &gpui::App) -> Option<Vec<[String; 3]>> {
        let list = self.extension.as_ref()?.list.read(cx);
        let today = list.today();
        let lines = list.found()?.iter().map(|found| {
            let standing = list.standing(found.browser);
            let button = match standing {
                Standing::Connected => words::DISCONNECT,
                _ => words::SET_UP,
            };
            [
                found.browser.name().to_owned(),
                words::standing(standing, today),
                button.to_owned(),
            ]
        });
        Some(lines.collect())
    }

    #[cfg(test)]
    pub(crate) fn browser_panel(&self) -> Option<Entity<Panel>> {
        match &self.over {
            Some((Over::Browser(panel), _)) => Some(panel.clone()),
            _ => None,
        }
    }

    /// The browser whose button has the focus.
    #[cfg(all(test, unix))]
    pub(crate) fn browser_focus(&self, window: &Window) -> Option<Browser> {
        let row = self.extension.as_ref()?;
        let has_focus = |it: &Browser| row.button(*it).is_some_and(|it| it.is_focused(window));
        Browser::ALL.into_iter().find(has_focus)
    }

    /// Why nothing was disconnected, or a setup not undone.
    #[cfg(all(test, unix))]
    pub(crate) fn extension_refusal(&self) -> Option<gpui::SharedString> {
        self.refusal(Row::Extension)
    }
}
