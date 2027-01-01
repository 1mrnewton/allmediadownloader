//! Downloads whose link has expired or is refused (§5.4.1, §5.12): their rows
//! lead to the page where the browser gets another one, and to a dialog that
//! takes one the user has already.

use std::rc::{Rc, Weak};

use allmedia_core::{CoreError, FailureKind, FreshLink, JobId};
use gpui::{
    App, AppContext, AsyncApp, ClickEvent, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, KeyDownEvent, ParentElement, Render, Styled, Subscription,
    Task, Window, div, prelude::*, px,
};
use tracing::warn;

use super::{
    MainView,
    model::{Downloads, Row, State},
    words,
};
use crate::{
    settings::{note, overlay::Overlay},
    theme::{
        BUTTON_MIN_W, DIALOG_TITLE_MAX_LINES, DIALOG_W, FeaturesExt, SP_8, SP_16, SP_20, TEXT_LG,
        TEXT_MD, TextExt, Theme, features_name,
    },
    ui::{
        Button, ButtonKind, ButtonSize, Field, FieldEvent, FieldLook, close_open_menu, cut_text,
        cycle_focus, tab_direction, whole_text,
    },
};

/// What the row says while the browser is to get the link.
const HINT: &str = "Press the download in your browser again";
/// The same with room for a second sentence.
const TO_DO: &str =
    "Press the download in your browser again. This download then goes on with the new link.";

impl Row {
    fn fresh_link(&self) -> Option<FreshLink> {
        self.job.details.fresh_link
    }

    /// Whether another link from the job's page is what it needs. A server
    /// that only refuses may want a login as well.
    pub(super) fn needs_fresh_link(&self) -> bool {
        let details = &self.job.details;
        let is_gone = details.failure == Some(FailureKind::Server)
            && details.facts.status == Some(410)
            && !details.facts.cookies_sent;
        self.state() == State::Failed
            && (is_gone || details.failure == Some(FailureKind::LinkExpired))
            && self.fresh_link().is_some_and(|link| link.has_page)
    }

    fn awaits_link(&self) -> bool {
        self.fresh_link().is_some_and(|link| link.is_awaited)
    }

    pub(super) fn link_hint(&self) -> Option<&'static str> {
        (self.has_failed() && self.awaits_link()).then_some(HINT)
    }

    pub(super) fn link_to_do(&self) -> Option<&'static str> {
        (self.has_failed() && self.awaits_link()).then_some(TO_DO)
    }
}

impl Downloads {
    /// The one download of these that another link would help. Each has its
    /// own, so there is none for several.
    pub(super) fn needs_link(&self, ids: &[JobId], from_page: bool) -> Option<JobId> {
        let [id] = ids else {
            return None;
        };
        let link = self.get(*id)?.fresh_link()?;
        (link.has_page || !from_page).then_some(*id)
    }
}

/// The links that the user has confirmed, while they are looked at. The view
/// keeps this and not the dialog, which can go with its window before there is
/// an answer.
#[derive(Default)]
pub(super) struct Looks(Rc<()>);

impl Looks {
    /// Each look holds one of these until its end, whatever that is.
    fn is_any(&self) -> bool {
        Rc::strong_count(&self.0) > 1
    }
}

/// The dialog that takes a link, while it is open.
pub(super) struct Linking {
    dialog: Entity<LinkDialog>,
    _closed: Subscription,
}

impl MainView {
    /// Opens the page of a download in the browser. The next link that comes
    /// from there and leads to its file is the download's.
    pub(super) fn get_fresh_link(&mut self, ids: &[JobId], cx: &mut Context<Self>) {
        let Some(id) = self.list.needs_link(ids, true) else {
            return;
        };
        self.user_has_more(cx);
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let page = core.wait_for_fresh_link(id).await;
            let _ = this.update(cx, |this, cx| match page {
                Ok(page) => (this.open_page.clone())(&page, cx),
                Err(e) => {
                    warn!("{e}");
                    this.complain(words::no_link_error(&e), cx);
                }
            });
        })
        .detach();
    }

    /// Asks for a link for this download.
    pub(super) fn use_another_link(
        &mut self,
        ids: &[JobId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.list.needs_link(ids, false);
        let Some(row) = id.and_then(|id| self.list.get(id)) else {
            return;
        };
        let (id, name, core) = (row.job.id, row.name().into_owned(), self.core.clone());
        let main = cx.weak_entity();
        let refused = {
            let (main, name) = (main.clone(), name.clone());
            move |why: String, cx: &mut App| {
                let text = words::link_refused(&why, &name);
                let _ = main.update(cx, |this, cx| this.complain(text, cx));
            }
        };
        let go_on = move |link: String, cx: &mut Context<LinkDialog>| {
            let _ = main.update(cx, |this, cx| this.user_has_more(cx));
            let core = core.clone();
            cx.background_spawn(async move { core.use_link(id, &link).await })
        };
        let looks = Rc::downgrade(&self.looks.0);
        let dialog = cx.new(|cx| {
            let (go_on, refused) = (Box::new(go_on), Rc::new(refused));
            LinkDialog::open(&name, go_on, refused, looks, window, cx)
        });
        let closed = cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
            this.linking = None;
            cx.notify();
        });
        self.linking = Some(Linking {
            dialog,
            _closed: closed,
        });
        cx.notify();
    }

    /// Whether a link is being looked at that the user has confirmed, in this
    /// window or in one that has closed.
    pub(super) fn looks_at_link(&self) -> bool {
        self.looks.is_any()
    }

    pub(super) fn link_dialog(&self) -> Option<Entity<LinkDialog>> {
        self.linking.as_ref().map(|open| open.dialog.clone())
    }
}

impl Linking {
    /// The window goes, and the dialog with it. A link that was confirmed
    /// counts all the same.
    pub(super) fn leave(self, cx: &mut App) {
        let looking = self.dialog.update(cx, |dialog, _| dialog.looking.take());
        if let Some(looking) = looking {
            looking.detach();
        }
    }
}

/// Says why a download did not go on with a link, where the dialog can't.
type Refused = Rc<dyn Fn(String, &mut App)>;

/// Goes on with a link, or says why not.
type GoOn = Box<dyn Fn(String, &mut Context<LinkDialog>) -> Task<Result<(), CoreError>>>;

pub(super) struct LinkDialog {
    title: String,
    link: Entity<Field>,
    go_on: GoOn,
    refused: Refused,
    /// The link is being looked at. Dropped with the dialog, that ends; see
    /// [`Linking::leave`].
    looking: Option<Task<()>>,
    /// Of [`Looks`].
    looks: Weak<()>,
    cancel: FocusHandle,
    action: FocusHandle,
    overlay: Overlay,
    _entered: Subscription,
}

impl EventEmitter<DismissEvent> for LinkDialog {}

impl LinkDialog {
    /// An open menu closes, and the field has the focus.
    fn open(
        name: &str,
        go_on: GoOn,
        refused: Refused,
        looks: Weak<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        close_open_menu(window, cx);
        let look = FieldLook {
            data: true,
            ..FieldLook::default()
        };
        let link = cx.new(|cx| Field::new("another link", look, "Paste a link", "", window, cx));
        let entered = cx.subscribe_in(&link, window, |dialog, _, event, window, cx| {
            // Return may be held down since before the dialog opened. Then
            // there is no link yet.
            let is_empty = dialog.link.read(cx).text(cx).trim().is_empty();
            if matches!(event, FieldEvent::Entered) && !is_empty {
                dialog.look(window, cx);
            }
        });
        Self {
            title: format!("Use another link for “{name}”"),
            overlay: Overlay::open(&link.focus_handle(cx), window, cx),
            link,
            go_on,
            refused,
            looking: None,
            looks,
            cancel: cx.focus_handle(),
            action: cx.focus_handle(),
            _entered: entered,
        }
    }

    #[cfg(test)]
    pub(super) fn error(&self, cx: &gpui::App) -> Option<String> {
        self.link.read(cx).error().map(ToString::to_string)
    }

    #[cfg(test)]
    pub(super) fn is_looking(&self) -> bool {
        self.looking.is_some()
    }

    /// Has the link looked at. The dialog closes when the download goes on.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.looking.is_some() || self.overlay.is_closing() {
            return;
        }
        let link = self.link.read(cx).text(cx).trim().to_owned();
        if link.is_empty() {
            window.focus(&self.link.focus_handle(cx));
            return self.refuse("Paste a link first.".to_owned(), cx);
        }
        let (answer, refused) = ((self.go_on)(link.clone(), cx), self.refused.clone());
        let look = self.looks.upgrade();
        self.looking = Some(cx.spawn_in(window, async move |dialog, cx| {
            let _look = look;
            let why = answer.await.err().map(|e| {
                warn!("{e}");
                words::link_error(&e, &link)
            });
            let in_dialog = dialog.update_in(cx, |dialog, window, cx| {
                dialog.looking = None;
                match &why {
                    None => dialog.overlay.close(window, cx),
                    // Another one may stand there by now.
                    Some(why) if dialog.link.read(cx).text(cx).trim() == link => {
                        dialog.refuse(why.clone(), cx);
                    }
                    Some(_) => {}
                }
                cx.notify();
            });
            // The window has closed. That it goes on can be seen in the list.
            if let (Err(_), Some(why)) = (in_dialog, why) {
                // What goes through `cx` itself needs the window.
                let app: &mut AsyncApp = cx;
                let _ = app.update(|cx| refused(why, cx));
            }
        }));
        cx.notify();
    }

    fn refuse(&self, why: String, cx: &mut Context<Self>) {
        self.link.update(cx, |field, cx| field.set_error(why, cx));
        cx.notify();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.looking = None;
        self.overlay.close(window, cx);
    }

    /// The second half of a double click is no answer when the first one
    /// opened the dialog under the pointer.
    fn on_action(&mut self, click: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if click.click_count() < 2 {
            self.look(window, cx);
        }
    }

    /// Return and Escape belong to the dialog, wherever the focus is in it. The
    /// field says itself that Return was pressed.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                // Held down since before the dialog opened, it is no answer.
                if !event.is_held {
                    self.look(window, cx);
                }
            }
            "escape" => {
                cx.stop_propagation();
                self.cancel(window, cx);
            }
            _ => {}
        }
    }

    /// Tab goes round inside. The other keys go on: a key that was stopped is
    /// a letter that is not typed.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = tab_direction(&event.keystroke) {
            cx.stop_propagation();
            cycle_focus(self.overlay.panel(), back, window, cx);
        }
    }
}

impl Render for LinkDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        // For the tests, which look for them by name.
        let named = |name: &'static str, button: Button| {
            div().debug_selector(move || name.into()).child(button)
        };
        let error = self.link.read(cx).error().cloned();
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(SP_8))
            .mt(px(SP_20))
            .child(named(
                "link cancel",
                Button::new("cancel", "Cancel")
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .focus_handle(&self.cancel)
                    .on_press(cx.listener(|dialog, _, window, cx| dialog.cancel(window, cx))),
            ))
            .child(named(
                "link action",
                Button::new("use", "Use link")
                    .kind(ButtonKind::Primary)
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .busy(self.looking.is_some())
                    .focus_handle(&self.action)
                    .on_press(cx.listener(Self::on_action)),
            ));
        let panel = self
            .overlay
            .surface(DIALOG_W, &t)
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .child(
                cut_text("title", self.title.clone(), DIALOG_TITLE_MAX_LINES)
                    .text(TEXT_LG)
                    .features(features_name())
                    .text_color(t.text_primary),
            )
            .child(
                div()
                    .mt(px(SP_8))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .child(whole_text(
                        "It has to lead to the same file. The download then goes on from where \
                         it stopped.",
                    )),
            )
            .child(div().mt(px(SP_16)).child(self.link.clone()))
            .children(error.map(|error| note(whole_text(error), t.state_failed)))
            .child(buttons);
        self.overlay.draw(panel, cx)
    }
}
