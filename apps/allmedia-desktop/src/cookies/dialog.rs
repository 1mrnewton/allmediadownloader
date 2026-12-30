//! The dialog that asks before cookies are taken (§5.13, §5.12): from a file
//! the user picked, or from the browser extension.

use gpui::{
    ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle, IntoElement,
    KeyDownEvent, Render, SharedString, Subscription, Window, div, prelude::*, px,
};

use super::{
    offer::Offer,
    saved::Cookies,
    words::{self, Place},
};
use crate::{
    settings::overlay::Overlay,
    theme::{
        BUTTON_MIN_W, DIALOG_TITLE_MAX_LINES, DIALOG_W, FeaturesExt, SP_8, SP_12, SP_16, SP_20,
        TEXT_LG, TEXT_MD, TEXT_SM, TextExt, Theme, features_name,
    },
    ui::{
        Button, ButtonKind, ButtonSize, Select, Selected, close_open_menu, cut_text, cycle_focus,
        focus_keeper_in, in_menu, message, tab_direction, whole_text,
    },
};

/// The user pressed Import with this site chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Taken(pub(super) String);

pub(super) struct CookieDialog {
    offer: Offer,
    place: Place,
    /// What it would replace is there.
    cookies: Entity<Cookies>,
    select: Option<Entity<Select>>,
    cancel: FocusHandle,
    import: FocusHandle,
    overlay: Overlay,
    _changes: Vec<Subscription>,
}

impl EventEmitter<Taken> for CookieDialog {}
impl EventEmitter<DismissEvent> for CookieDialog {}

impl CookieDialog {
    /// An open menu closes, and Import has the focus.
    pub(super) fn open(
        offer: Offer,
        place: Place,
        cookies: Entity<Cookies>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        close_open_menu(window, cx);
        let import = cx.focus_handle();
        let mut changes = vec![cx.observe(&cookies, |_, _, cx| cx.notify())];
        let select = offer.has_choice().then(|| {
            let sites: Vec<_> = offer.sites.iter().map(|site| words::shown(site)).collect();
            cx.new(|cx| Select::new(sites, offer.chosen, cx))
        });
        if let Some(select) = &select {
            changes.push(cx.subscribe(select, |dialog, _, Selected(ix), cx| {
                dialog.offer.chosen = *ix;
                cx.notify();
            }));
        }
        Self {
            offer,
            place,
            cookies,
            select,
            cancel: cx.focus_handle(),
            overlay: Overlay::open(&import, window, cx),
            import,
            _changes: changes,
        }
    }

    fn title(&self) -> String {
        words::title((!self.offer.has_choice()).then(|| self.offer.site()))
    }

    /// What it says under the body, if anything.
    fn notes(&self, cx: &gpui::App) -> [Option<SharedString>; 2] {
        let site = self.offer.site();
        let replaces = self.cookies.read(cx).has(site);
        [
            replaces.then(|| words::replaces(site).into()),
            self.offer.left_out.clone(),
        ]
    }

    /// All that can be read in it.
    #[cfg(test)]
    pub(super) fn texts(&self, cx: &gpui::App) -> Vec<String> {
        let mut texts = vec![self.title(), words::body(self.offer.site(), self.place)];
        texts.extend(self.offer.missing.iter().map(ToString::to_string));
        let notes = self.notes(cx).into_iter().flatten();
        texts.extend(notes.map(|note| note.to_string()));
        if self.select.is_some() {
            texts.extend(self.offer.sites.iter().map(|site| words::shown(site)));
        }
        texts
    }

    #[cfg(test)]
    pub(super) fn site(&self) -> &str {
        self.offer.site()
    }

    /// The control that has the focus.
    #[cfg(test)]
    pub(super) fn focused(&self, window: &Window, cx: &gpui::App) -> Option<&'static str> {
        use gpui::Focusable;
        let select = self.select.as_ref().map(|select| select.focus_handle(cx));
        [
            ("site", select),
            ("cancel", Some(self.cancel.clone())),
            ("import", Some(self.import.clone())),
        ]
        .into_iter()
        .find_map(|(name, focus)| focus?.is_focused(window).then_some(name))
    }

    fn take(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.overlay.is_closing() {
            // First what is wanted: nobody listens to a closed dialog.
            cx.emit(Taken(self.offer.site().to_owned()));
            self.overlay.close(window, cx);
        }
    }

    /// The second half of a double click is no answer when the first one
    /// opened the dialog under the pointer.
    fn on_import(&mut self, click: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if click.click_count() < 2 {
            self.take(window, cx);
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay.close(window, cx);
    }

    /// Return and Escape belong to the dialog, wherever the focus is in it.
    /// Space presses the control that has the focus.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The menu of the select is over the dialog and answers first.
        if event.keystroke.modifiers.modified() || in_menu(window) {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                // Held down since before the dialog opened, it is no answer.
                if !event.is_held {
                    self.take(window, cx);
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
            cycle_focus(self.overlay.panel(), back, window, cx);
        }
    }
}

impl Render for CookieDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        // For the tests, which look for them by name.
        let named = |name: &'static str, control: gpui::AnyElement| {
            div()
                .min_w_0()
                .debug_selector(move || name.into())
                .child(control)
        };
        let missing = self.offer.missing.clone();
        let missing = missing.map(|text| div().mt(px(SP_12)).child(message(false, text, &t)));
        let select = self.select.as_ref().map(|select| {
            div()
                .flex()
                .items_center()
                .gap(px(SP_12))
                .mt(px(SP_16))
                .child(
                    div()
                        .flex_none()
                        .text(TEXT_MD)
                        .text_color(t.text_primary)
                        .child("Site"),
                )
                .child(named("cookies site", select.clone().into_any_element()))
        });
        // The first comes and goes with the site that is chosen. Where it can
        // come it has its place, so that nothing moves.
        let [replaces, left_out] = self.notes(cx);
        let cookies = self.cookies.read(cx);
        let can_replace = self.offer.sites.iter().any(|site| cookies.has(site));
        let replaces = can_replace.then(|| replaces.unwrap_or_default());
        let notes: Vec<_> = [replaces, left_out].into_iter().flatten().collect();
        let notes = (!notes.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(SP_8))
                .mt(px(SP_12))
                .text(TEXT_SM)
                .text_color(t.text_tertiary)
                .children(
                    notes
                        .into_iter()
                        .map(|note| div().min_h(px(TEXT_SM.line)).child(whole_text(note))),
                )
        });
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(SP_8))
            .mt(px(SP_20))
            .child(named(
                "cookies cancel",
                Button::new("cancel", "Cancel")
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .focus_handle(&self.cancel)
                    .on_press(cx.listener(|dialog, _, window, cx| dialog.cancel(window, cx)))
                    .into_any_element(),
            ))
            .child(named(
                "cookies import",
                Button::new("import", "Import")
                    .kind(ButtonKind::Primary)
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .focus_handle(&self.import)
                    .on_press(cx.listener(Self::on_import))
                    .into_any_element(),
            ));
        let panel = self
            .overlay
            .surface(DIALOG_W, &t)
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .child(
                cut_text("title", self.title(), DIALOG_TITLE_MAX_LINES)
                    .text(TEXT_LG)
                    .features(features_name())
                    .text_color(t.text_primary),
            )
            .children(missing)
            .child(
                div()
                    .mt(px(SP_8))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .child(whole_text(words::body(self.offer.site(), self.place))),
            )
            .children(select)
            .children(notes)
            .child(buttons)
            .child(focus_keeper_in(self.overlay.panel(), &self.import, {
                let dialog = cx.weak_entity();
                move |cx| {
                    let dialog = dialog.upgrade();
                    dialog.is_some_and(|dialog| !dialog.read(cx).overlay.is_closing())
                }
            }));
        self.overlay.draw(panel, cx)
    }
}
