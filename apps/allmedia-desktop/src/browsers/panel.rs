//! The steps by which the extension gets into one browser (§5.13, §5.12).
//!
//! The user does them in the browser, and the native host does the last one.
//! Then the panel waits with them until the extension is heard: only that
//! shows that it works.

use gpui::{
    AnyElement, App, AsyncApp, ClickEvent, ClipboardItem, Context, DismissEvent, Div, Entity,
    EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent, Render, Window, div,
    prelude::*, px,
};

use super::{
    Browser, Extension, Failure, Found, List, Standing,
    host::{Installed, Stop},
    words::{self, Wanted},
};
use crate::{
    paths::SHOW_IN_FOLDER,
    settings::{
        overlay::Overlay,
        parts::{ReturnHeld, note},
    },
    theme::{
        BUTTON_MIN_W, CONTROL_MD, FeaturesExt, SHEET_W, SP_4, SP_8, SP_12, SP_16, SP_20, TEXT_LG,
        TEXT_MD, TEXT_SM, TextExt, Theme, features_data, features_name,
    },
    ui::{
        Button, ButtonKind, ButtonSize, Field, FieldEvent, FieldLook, cut_text, cycle_focus,
        focus_keeper_in, mark, message, path_line, path_sentence, tab_direction, whole_text,
    },
};

/// The ID of the add-on for Firefox: `extensions/browser/manifest.firefox.json`
/// fixes it.
pub(super) const FIREFOX_ID: &str = "allmedia@1mrnewton.github.io";

/// How far it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Nothing can be done from where the app is.
    Stuck,
    Steps,
    /// The native host is at work.
    Connecting,
    /// The browser may start the native host, and has to do so once.
    Waiting,
}

/// What was copied last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Copied {
    Page,
    Folder,
}

pub(crate) struct Panel {
    list: Entity<List>,
    browser: Browser,
    is_shut_in: bool,
    extension: Extension,
    stage: Stage,
    /// For the ID of the extension. Firefox has a fixed one.
    id: Option<Entity<Field>>,
    copied: Option<Copied>,
    /// Why the native host did not do it.
    failure: Option<Failure>,
    /// Ends the wait for the native host.
    stop: Stop,
    return_held: ReturnHeld,
    copy_page: FocusHandle,
    show: FocusHandle,
    copy_folder: FocusHandle,
    cancel: FocusHandle,
    /// The button at the right: Connect, and Done after it.
    action: FocusHandle,
    overlay: Overlay,
}

impl EventEmitter<DismissEvent> for Panel {}

impl Panel {
    pub(crate) fn open(
        list: Entity<List>,
        found: Found,
        return_held: ReturnHeld,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Found {
            browser,
            is_shut_in,
        } = found;
        cx.observe(&list, |_, _, cx| cx.notify()).detach();
        let extension = list.read(cx).extension(browser);
        let stage = match extension {
            Extension::Passing(_) => Stage::Stuck,
            _ => Stage::Steps,
        };
        let needs_id = stage == Stage::Steps && browser != Browser::Firefox;
        let id = needs_id.then(|| {
            let look = FieldLook {
                data: true,
                ..FieldLook::default()
            };
            let field = cx.new(|cx| Field::new("extension id", look, "", "", window, cx));
            cx.subscribe_in(&field, window, Self::on_field).detach();
            field
        });
        let action = cx.focus_handle();
        let first = id.as_ref().map(|id| id.focus_handle(cx));
        Self {
            list,
            browser,
            is_shut_in,
            extension,
            stage,
            id,
            copied: None,
            failure: None,
            stop: Stop::default(),
            return_held,
            copy_page: cx.focus_handle(),
            show: cx.focus_handle(),
            copy_folder: cx.focus_handle(),
            cancel: cx.focus_handle(),
            overlay: Overlay::open(first.as_ref().unwrap_or(&action), window, cx),
            action,
        }
    }

    fn on_field(
        &mut self,
        field: &Entity<Field>,
        event: &FieldEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Held down since before the panel opened, it is no answer.
            FieldEvent::Entered if self.return_held.is_on() => {}
            FieldEvent::Entered => self.act(window, cx),
            FieldEvent::Left => {
                // One that is not there yet is no mistake until Connect is
                // pressed.
                let text = field.read(cx).text(cx);
                let wrong = words::id_problem(text).filter(|_| !text.is_empty());
                if let Some(wrong) = wrong {
                    field.update(cx, |field, cx| field.set_error(wrong, cx));
                }
            }
            FieldEvent::Step { .. } => {}
        }
    }

    // ---- what it does -----------------------------------------------------------

    /// Does what the button at the right says.
    fn act(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay.is_closing() {
            return;
        }
        match self.stage {
            Stage::Steps => self.connect(window, cx),
            Stage::Connecting => {}
            Stage::Stuck | Stage::Waiting => self.overlay.close(window, cx),
        }
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = match &self.id {
            Some(field) => {
                let id = field.read(cx).text(cx).to_owned();
                if let Some(wrong) = words::id_problem(&id) {
                    window.focus(&field.focus_handle(cx));
                    field.update(cx, |field, cx| field.set_error(wrong, cx));
                    return;
                }
                id
            }
            None => FIREFOX_ID.to_owned(),
        };
        self.stage = Stage::Connecting;
        self.failure = None;
        cx.notify();
        let (browser, list, stop) = (self.browser, self.list.clone(), self.stop.clone());
        let done = list.update(cx, |list, cx| list.connect(browser, id, stop.clone(), cx));
        cx.spawn_in(window, async move |panel, cx| {
            let Installed { done, before } = done.await;
            if stop.is_raised() {
                if let Some(before) = before {
                    // The window may be gone as well, which `cx` itself needs.
                    let app: &mut AsyncApp = cx;
                    let _ = list.update(app, |list, cx| list.put_back(browser, before, cx));
                }
                return;
            }
            // The panel may have gone with its window. What was asked for is
            // done.
            let _ = panel.update_in(cx, |panel, window, cx| {
                cx.notify();
                if let Err(failure) = done {
                    panel.failure = Some(failure);
                    panel.stage = Stage::Steps;
                    return;
                }
                panel.stage = Stage::Waiting;
                if !panel.overlay.is_closing() {
                    window.focus(&panel.action);
                }
            });
        })
        .detach();
    }

    /// Leaves the entry of the browser as it was. While the native host is at
    /// work, that ends soon, and what it has done is undone.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stage == Stage::Connecting {
            self.stop.raise();
        }
        self.overlay.close(window, cx);
    }

    fn copy(&mut self, what: Copied, cx: &mut Context<Self>) {
        let text = match (what, &self.extension) {
            (Copied::Page, _) => words::page(self.browser).to_owned(),
            (Copied::Folder, Extension::At(folder)) => folder.display().to_string(),
            (Copied::Folder, _) => return,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(what);
        cx.notify();
    }

    fn show_folder(&self, cx: &mut Context<Self>) {
        if let Extension::At(folder) = &self.extension {
            let show = self.list.read(cx).show();
            show(folder, cx);
        }
    }

    // ---- keyboard ---------------------------------------------------------------

    /// Return and Escape belong to the panel, wherever the focus is in it.
    /// Space presses the control that has the focus. A field says itself that
    /// Return was pressed.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                // As in a field.
                if !event.is_held {
                    self.act(window, cx);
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

    // ---- drawing ----------------------------------------------------------------

    fn steps(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let browser = self.browser;
        let mut steps = vec![
            line(t)
                .child(words::open_page(browser))
                .child(data(words::page(browser), t))
                .child(self.copy_button(Copied::Page, cx))
                .into_any_element(),
        ];
        let on_page = line(t).child(words::on_page(browser));
        steps.push(on_page.into_any_element());
        steps.push(self.folder(t, cx).into_any_element());
        let last = match &self.id {
            Some(field) => part()
                .child(line(t).child(words::PASTE_ID))
                .child(field.clone()),
            None => part().child(line(t).child(words::PRESS_CONNECT)),
        };
        steps.push(last.child(self.problem(t, cx)).into_any_element());
        let steps = steps.into_iter().enumerate().map(|(ix, step)| {
            let number = div()
                .flex()
                .flex_none()
                .items_center()
                .w(px(SP_20))
                .h(px(CONTROL_MD))
                .text(TEXT_MD)
                .text_color(t.text_tertiary)
                .child(format!("{}.", ix + 1));
            div()
                .flex()
                .items_start()
                .child(number)
                .child(div().flex_1().min_w_0().child(step))
        });
        div()
            .flex()
            .flex_col()
            .mt(px(SP_12))
            .gap(px(SP_4))
            .children(steps)
    }

    /// What is wrong with the ID, or why the native host did not do it. There
    /// is always room for its one line: the panel is in the middle of the
    /// window, and the buttons would move away from under a press if it grew.
    fn problem(&self, t: &Theme, cx: &App) -> Div {
        let error = self.id.as_ref().and_then(|id| id.read(cx).error());
        let text: Option<AnyElement> = match (error, &self.failure) {
            (Some(error), _) => Some(cut_text("problem", error.clone(), 1).into_any_element()),
            (None, Some(Failure::Taken(entry))) => {
                let said = path_sentence("problem", words::TAKEN, entry.clone(), &[]);
                Some(said.into_any_element())
            }
            (None, Some(failure)) => {
                let text = words::failure(failure, Wanted::Connect, self.browser);
                Some(cut_text("problem", text, 1).into_any_element())
            }
            (None, None) => None,
        };
        let name = match error {
            Some(_) => "id error",
            None => "failure",
        };
        let text = text.map(|text| {
            let text = div().debug_selector(move || name.into()).child(text);
            note(text, t.state_failed).features(features_name())
        });
        div().flex_none().h(px(SP_4 + TEXT_SM.line)).children(text)
    }

    /// The step in which the folder of the extension is chosen.
    fn folder(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let step = part().child(line(t).child(words::load(self.browser)));
        let folder = match &self.extension {
            Extension::At(folder) => folder,
            Extension::NotMade => return step.child(small(words::NOT_MADE, t.state_warning)),
            Extension::Missing | Extension::Passing(_) => {
                return step.child(small(words::NO_FOLDER, t.state_failed));
            }
        };
        let show = Button::new("show folder", SHOW_IN_FOLDER)
            .size(ButtonSize::Small)
            .focus_handle(&self.show)
            .on_press(cx.listener(|panel, _, _, cx| panel.show_folder(cx)));
        let row = line(t)
            .child(
                div()
                    .min_w_0()
                    .features(features_data())
                    .text_color(t.text_secondary)
                    .child(path_line("extension folder", folder)),
            )
            .child(named("show folder", show))
            .child(self.copy_button(Copied::Folder, cx));
        step.child(row)
            .children(words::CHOOSE.map(|text| small(text, t.text_tertiary)))
    }

    fn copy_button(&self, what: Copied, cx: &mut Context<Self>) -> Div {
        let (name, label, focus) = match what {
            Copied::Page => ("copy page", words::COPY, &self.copy_page),
            Copied::Folder => ("copy path", words::COPY_PATH, &self.copy_folder),
        };
        let label = if self.copied == Some(what) {
            words::COPIED
        } else {
            label
        };
        let button = Button::new(name, label)
            .kind(ButtonKind::Quiet)
            .size(ButtonSize::Small)
            .focus_handle(focus)
            .on_press(cx.listener(move |panel, _, _, cx| panel.copy(what, cx)));
        named(name, button)
    }

    /// Whether the extension was heard, once it can be.
    fn is_connected(&self, cx: &App) -> bool {
        self.list.read(cx).standing(self.browser) == Standing::Connected
    }

    fn state(&self, t: &Theme, cx: &App) -> Div {
        let (sign, text, ink) = if self.is_connected(cx) {
            let sign = mark("mark-done", t.state_done);
            (Some(sign), words::CONNECTED, t.text_primary)
        } else {
            (None, words::WAITING, t.text_tertiary)
        };
        div()
            .debug_selector(|| "state".into())
            .flex()
            .items_center()
            .gap(px(SP_4))
            .mt(px(SP_16))
            .text(TEXT_MD)
            .text_color(ink)
            .children(sign)
            .child(text)
    }

    fn body(&self) -> String {
        match (self.stage, &self.extension) {
            (_, Extension::Passing(why)) => words::passing(*why).to_owned(),
            (Stage::Waiting, _) => words::open_popup(self.browser, self.is_shut_in),
            _ => words::body(self.browser),
        }
    }

    /// What the button at the right says.
    fn action(&self) -> &'static str {
        match self.stage {
            Stage::Stuck => "Close",
            Stage::Steps | Stage::Connecting => "Connect",
            Stage::Waiting => "Done",
        }
    }

    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let can_cancel = matches!(self.stage, Stage::Steps | Stage::Connecting);
        let cancel = can_cancel.then(|| {
            let cancel = Button::new("cancel", "Cancel")
                .size(ButtonSize::Large)
                .min_width(BUTTON_MIN_W)
                .focus_handle(&self.cancel)
                .on_press(cx.listener(|panel, _, window, cx| panel.cancel(window, cx)));
            named("set up cancel", cancel)
        });
        let action = Button::new("action", self.action())
            .kind(ButtonKind::Primary)
            .size(ButtonSize::Large)
            .min_width(BUTTON_MIN_W)
            .busy(self.stage == Stage::Connecting)
            .focus_handle(&self.action)
            .on_press(cx.listener(|panel, click: &ClickEvent, window, cx| {
                // The second half of a double click is no answer to what the
                // first one has brought.
                if click.click_count() < 2 {
                    panel.act(window, cx);
                }
            }));
        div()
            .flex()
            .flex_none()
            .justify_end()
            .gap(px(SP_8))
            .mt(px(SP_20))
            .children(cancel)
            .child(named("set up action", action))
    }
}

/// For the tests, which look for them by name.
fn named(name: &'static str, control: impl IntoElement) -> Div {
    div()
        .flex_none()
        .debug_selector(move || name.into())
        .child(control)
}

/// A step that has more than one line.
fn part() -> Div {
    div().flex().flex_col()
}

fn line(t: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(CONTROL_MD))
        .gap(px(SP_8))
        .text(TEXT_MD)
        .text_color(t.text_primary)
}

fn small(text: &'static str, ink: gpui::Hsla) -> Div {
    div().text(TEXT_SM).text_color(ink).child(text)
}

/// An address, to be read letter by letter.
fn data(text: &'static str, t: &Theme) -> Div {
    div()
        .features(features_data())
        .text_color(t.text_secondary)
        .child(text)
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let below: Option<AnyElement> = match self.stage {
            Stage::Stuck => None,
            Stage::Steps | Stage::Connecting => Some(self.steps(&t, cx).into_any_element()),
            Stage::Waiting => Some(self.state(&t, cx).into_any_element()),
        };
        let warning = (self.is_shut_in && self.stage != Stage::Stuck).then(|| {
            div()
                .debug_selector(|| "shut in".into())
                .mt(px(SP_12))
                .child(message(false, words::SHUT_IN, &t))
        });
        let panel = self
            .overlay
            .surface(SHEET_W, &t)
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .text(TEXT_LG)
                    .text_color(t.text_primary)
                    .child(words::title(self.browser)),
            )
            .child(
                div()
                    .mt(px(SP_8))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .child(whole_text(self.body())),
            )
            .children(warning)
            .children(below)
            .child(self.buttons(cx))
            .child(focus_keeper_in(self.overlay.panel(), &self.action, {
                let panel = cx.weak_entity();
                move |cx| {
                    let panel = panel.upgrade();
                    panel.is_some_and(|panel| !panel.read(cx).overlay.is_closing())
                }
            }));
        self.overlay.draw(panel, cx)
    }
}

/// For the tests: what the panel says and where it is.
#[cfg(test)]
#[cfg(unix)]
impl Panel {
    /// All that can be read in it.
    pub(crate) fn texts(&self, cx: &App) -> Vec<String> {
        let mut texts = vec![words::title(self.browser), self.body()];
        if self.is_shut_in && self.stage != Stage::Stuck {
            texts.push(words::SHUT_IN.to_owned());
        }
        if matches!(self.stage, Stage::Steps | Stage::Connecting) {
            texts.push(words::open_page(self.browser));
            texts.push(words::page(self.browser).to_owned());
            texts.push(words::on_page(self.browser).to_owned());
            texts.push(words::load(self.browser).to_owned());
            texts.push(match &self.extension {
                Extension::At(folder) => folder.display().to_string(),
                Extension::NotMade => words::NOT_MADE.to_owned(),
                _ => words::NO_FOLDER.to_owned(),
            });
            texts.push(match self.id {
                Some(_) => words::PASTE_ID.to_owned(),
                None => words::PRESS_CONNECT.to_owned(),
            });
        }
        if self.stage == Stage::Waiting {
            let state = if self.is_connected(cx) {
                words::CONNECTED
            } else {
                words::WAITING
            };
            texts.push(state.to_owned());
        }
        texts.extend(self.failure());
        texts.push(self.action().to_owned());
        texts
    }

    pub(crate) fn failure(&self) -> Option<String> {
        let failure = self.failure.as_ref()?;
        Some(words::failure(failure, Wanted::Connect, self.browser).to_string())
    }

    /// What is said to be wrong with the ID.
    pub(crate) fn id_error(&self, cx: &App) -> Option<String> {
        let error = self.id.as_ref()?.read(cx).error();
        error.map(ToString::to_string)
    }

    pub(super) fn list(&self) -> Entity<List> {
        self.list.clone()
    }

    pub(crate) fn is_connecting(&self) -> bool {
        self.stage == Stage::Connecting
    }

    /// The control that has the focus.
    pub(crate) fn focused(&self, window: &Window, cx: &App) -> Option<&'static str> {
        let id = self.id.as_ref().map(|id| id.focus_handle(cx));
        [
            ("copy page", Some(self.copy_page.clone())),
            ("show folder", Some(self.show.clone())),
            ("copy path", Some(self.copy_folder.clone())),
            ("id", id),
            ("cancel", Some(self.cancel.clone())),
            ("action", Some(self.action.clone())),
        ]
        .into_iter()
        .find_map(|(name, focus)| focus?.is_focused(window).then_some(name))
    }
}
