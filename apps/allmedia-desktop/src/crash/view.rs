//! The dialog that offers the report of a crash (§5.23), once: to read, to
//! copy, and to post as an issue on GitHub. The app sends nothing itself. It
//! opens the page for a new issue with the report filled in, and the user
//! reads it there and posts it, or does not.

use std::rc::Rc;

use allmedia_log::crash::Report;
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle, IntoElement,
    KeyBinding, KeyDownEvent, Render, Window, div, prelude::*, px,
};

use super::text_box::TextBox;
use crate::{
    APP_NAME, REPOSITORY,
    input::{Copy, SelectAll},
    settings::overlay::Overlay,
    theme::{BUTTON_MIN_W, SHEET_W, SP_8, SP_12, SP_20, TEXT_LG, TEXT_MD, TextExt, Theme},
    ui::{Button, ButtonKind, ButtonSize, cycle_focus, focus_keeper, tab_direction},
};

/// The key contexts of the panel: that of every dialog, and its own.
const CONTEXTS: &str = "Dialog CrashReport";
const CONTEXT: &str = "CrashReport";

const BODY: &str = "A report was saved on this computer. Nothing has been sent. You can read it \
                    here and, if you want, post it as an issue on GitHub.";

/// Opens a link in the browser. The tests put something else here.
pub(crate) type OpenLink = Rc<dyn Fn(&str, &mut App)>;

/// Something was done that the dialog does not show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CrashEvent {
    Copied,
}

pub(crate) struct CrashDialog {
    report: Report,
    text: Entity<TextBox>,
    copy: FocusHandle,
    keep: FocusHandle,
    issue: FocusHandle,
    overlay: Overlay,
    open_link: OpenLink,
}

impl EventEmitter<CrashEvent> for CrashDialog {}
impl EventEmitter<DismissEvent> for CrashDialog {}

impl CrashDialog {
    /// Opens the dialog, with the focus on its action.
    pub(super) fn open(
        report: Report,
        open_link: OpenLink,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let context = Some(CONTEXT);
        cx.bind_keys([
            KeyBinding::new("secondary-c", Copy, context),
            KeyBinding::new("secondary-a", SelectAll, context),
        ]);
        cx.new(|cx| {
            let text = cx.new(|cx| TextBox::new(report.text(), cx));
            // Whether there is something to copy follows the selection.
            cx.observe(&text, |_, _, cx| cx.notify()).detach();
            let issue = cx.focus_handle();
            Self {
                report,
                text,
                copy: cx.focus_handle(),
                keep: cx.focus_handle(),
                overlay: Overlay::open(&issue, window, cx),
                issue,
                open_link,
            }
        })
    }

    /// "Don’t send". The report stays in its folder.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay.close(window, cx);
    }

    fn open_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // While the panel fades out, Tab and Return still get here.
        if self.overlay.is_closing() {
            return;
        }
        // With the text that is in the box, where every character can be seen.
        let shown = self.text.read(cx).text();
        let link = self.report.issue_url_as_shown(REPOSITORY, shown);
        (self.open_link)(&link, cx);
        self.overlay.close(window, cx);
    }

    /// Copies all of the report, as it stands in the box.
    fn copy_all(&mut self, cx: &mut Context<Self>) {
        let text = self.text.read(cx).text().to_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.emit(CrashEvent::Copied);
    }

    /// The keys that no button has taken. Unlike in other dialogs, Return
    /// presses the button that has the focus, whichever it is: nobody who
    /// stands on "Don’t send" may have the report open in the browser.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // No key gets out.
        cx.stop_propagation();
        if let Some(back) = tab_direction(&event.keystroke) {
            return cycle_focus(self.overlay.panel(), back, window, cx);
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.close(window, cx),
            // Held down since before the dialog opened, it is no answer.
            "enter" if !event.is_held => self.open_issue(window, cx),
            _ => self.text.update(cx, |text, cx| text.on_key(event, cx)),
        }
    }

    #[cfg(test)]
    pub(crate) fn report(&self) -> &Report {
        &self.report
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> &Entity<TextBox> {
        &self.text
    }

    /// What can have the focus, in the order of Tab.
    #[cfg(test)]
    pub(super) fn stops(&self, cx: &App) -> [FocusHandle; 4] {
        let text = self.text.read(cx).focus().clone();
        [
            text,
            self.copy.clone(),
            self.keep.clone(),
            self.issue.clone(),
        ]
    }
}

impl Render for CrashDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let has_selection = !self.text.read(cx).selected().is_empty();
        let copy = Button::new("copy", "Copy report")
            .kind(ButtonKind::Quiet)
            .size(ButtonSize::Large)
            .focus_handle(&self.copy)
            .on_press(cx.listener(|this, _, _, cx| this.copy_all(cx)));
        let keep = Button::new("keep", "Don’t send")
            .size(ButtonSize::Large)
            .min_width(BUTTON_MIN_W)
            .focus_handle(&self.keep)
            .on_press(cx.listener(|this, _, window, cx| this.close(window, cx)));
        let issue = Button::new("issue", "Open GitHub issue")
            .kind(ButtonKind::Primary)
            .size(ButtonSize::Large)
            .min_width(BUTTON_MIN_W)
            .focus_handle(&self.issue)
            .on_press(cx.listener(|this, _, window, cx| this.open_issue(window, cx)));
        // For the tests, which look for them by name.
        let named = |name: &'static str, button: Button| {
            div().debug_selector(move || name.into()).child(button)
        };
        let panel = self
            .overlay
            .surface(SHEET_W, &t)
            .key_context(CONTEXTS)
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.text.update(cx, |text, cx| text.select_all(cx));
            }))
            // The Edit menu offers what has a handler here.
            .when(has_selection, |panel| {
                panel.on_action(cx.listener(|this, _: &Copy, _, cx| {
                    this.text.read(cx).copy_selected(cx);
                }))
            })
            .child(
                div()
                    .text(TEXT_LG)
                    .text_color(t.text_primary)
                    .child(format!("{APP_NAME} quit unexpectedly")),
            )
            .child(
                div()
                    .mt(px(SP_8))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .child(BODY),
            )
            .child(div().mt(px(SP_12)).child(self.text.clone()))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .mt(px(SP_20))
                    .child(named("copy", copy))
                    .child(
                        div()
                            .flex()
                            .gap(px(SP_8))
                            .child(named("keep", keep))
                            .child(named("issue", issue)),
                    ),
            )
            // While it waits for an answer, nothing behind it gets the keys.
            .child(focus_keeper(self.overlay.panel(), {
                let dialog = cx.weak_entity();
                move |cx| {
                    dialog
                        .upgrade()
                        .is_some_and(|dialog| !dialog.read(cx).overlay.is_closing())
                }
            }));
        self.overlay.draw(panel, cx)
    }
}
