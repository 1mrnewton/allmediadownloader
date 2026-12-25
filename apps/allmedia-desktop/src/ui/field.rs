//! The fields of §5.8. A [`Field`] has something to type in: text, a number
//! with its unit, or a time. A [`path_field`] shows a path that is chosen and
//! not typed.
//!
//! A field holds what is being typed and knows nothing of values. When the
//! user is done it says so with a [`FieldEvent`]; whoever owns the field reads
//! the text and answers with [`Field::set_text`] or [`Field::set_error`].

use std::path::Path;

use gpui::{
    AnyElement, App, Context, Div, Element, ElementId, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, GlobalElementId, InspectorElementId, IntoElement, KeyDownEvent,
    LayoutId, Pixels, Render, SharedString, Style, Window, div, prelude::*, px, relative,
};

use super::{
    fitted::{path_line, text_width},
    focus::is_keyboard_nav,
};
use crate::{
    input::{SelectAll, Submit, TextInput},
    theme::{
        BORDER, CARET_W, CONTROL_MD, FeaturesExt, R_MD, Ring, SP_8, SP_12, TEXT_MD, TextExt, Theme,
        features_data, focus_ring,
    },
};

/// What the user did in the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldEvent {
    /// The focus has gone to something else.
    Left,
    /// Return.
    Entered,
    /// Up or Down, with Shift for ten steps at once. Only from a field that
    /// has steps.
    Step { up: bool, big: bool },
}

/// How a field looks.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FieldLook {
    /// `None` fills the room there is.
    pub(crate) width: Option<f32>,
    /// Stands inside the right edge, and the text beside it.
    pub(crate) unit: Option<&'static str>,
    /// The field holds a number that Up and Down change.
    pub(crate) steps: bool,
    /// A path or a command: the zero is slashed.
    pub(crate) data: bool,
}

pub(crate) struct Field {
    /// For the tests to find it.
    name: &'static str,
    look: FieldLook,
    input: Entity<TextInput>,
    /// The text when it was looked at last.
    seen: SharedString,
    /// What Escape brings back.
    settled: SharedString,
    error: Option<SharedString>,
    disabled: bool,
}

impl EventEmitter<FieldEvent> for Field {}

impl Focusable for Field {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Field {
    pub(crate) fn new(
        name: &'static str,
        look: FieldLook,
        placeholder: &'static str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new(placeholder, cx));
        let focus = input.focus_handle(cx);
        cx.observe(&input, |field, _, cx| field.look_at_text(cx))
            .detach();
        cx.subscribe(&input, |_, _, _: &Submit, cx| cx.emit(FieldEvent::Entered))
            .detach();
        cx.on_blur(&focus, window, |field, window, cx| {
            // Another window has come to the front. Nobody is done here.
            if !field.focus_handle(cx).is_focused(window) {
                // Nothing stays selected behind the user's back.
                let text = field.text(cx).to_owned();
                field.write(&text, window, cx);
                cx.emit(FieldEvent::Left);
            }
        })
        .detach();
        cx.on_focus(&focus, window, |field, window, cx| {
            // Reached with Tab, the text is there to be replaced.
            if is_keyboard_nav(cx) && !field.text(cx).is_empty() {
                window.dispatch_action(Box::new(SelectAll), cx);
            }
        })
        .detach();
        let mut field = Self {
            name,
            look,
            input,
            seen: SharedString::default(),
            settled: SharedString::default(),
            error: None,
            disabled: false,
        };
        field.set_text(text, window, cx);
        field
    }

    pub(crate) fn text<'a>(&self, cx: &'a App) -> &'a str {
        self.input.read(cx).text()
    }

    /// The text of the value that is in force, in place of whatever was
    /// typed.
    pub(crate) fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.settled = text.to_owned().into();
        self.seen = self.settled.clone();
        if self.text(cx) != text {
            self.write(text, window, cx);
        }
        cx.notify();
    }

    /// Another value has come into force. If the user is typing the next one
    /// just now, that stays, to be looked at when they are done. Says whether
    /// it is so; if not, nothing has changed.
    pub(crate) fn settle_behind(&mut self, text: &str, window: &Window, cx: &App) -> bool {
        let is_typing = self.is_edited(cx) && self.focus_handle(cx).is_focused(window);
        if is_typing {
            self.settled = text.to_owned().into();
        }
        is_typing
    }

    fn write(&self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.clear(cx);
            input.replace_text_in_range(None, text, window, cx);
        });
    }

    /// Says what is wrong with the text, until it is changed.
    pub(crate) fn set_error(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }

    /// The text of the value in force.
    pub(crate) fn settled(&self) -> &str {
        &self.settled
    }

    /// Whether it says something else than the value in force.
    pub(crate) fn is_edited(&self, cx: &App) -> bool {
        self.text(cx) != self.settled.as_ref()
    }

    pub(crate) fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub(crate) fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if self.disabled != disabled {
            self.disabled = disabled;
            cx.notify();
        }
    }

    fn look_at_text(&mut self, cx: &mut Context<Self>) {
        // The caret has moved, or the text was set from here.
        if self.text(cx) == self.seen.as_ref() {
            return;
        }
        self.seen = self.text(cx).to_owned().into();
        self.error = None;
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &event.keystroke.modifiers;
        if m.control || m.alt || m.platform || m.function {
            return;
        }
        match event.keystroke.key.as_str() {
            key @ ("up" | "down") if self.look.steps => {
                cx.stop_propagation();
                cx.emit(FieldEvent::Step {
                    up: key == "up",
                    big: m.shift,
                });
            }
            "escape" if self.is_edited(cx) || self.error.is_some() => {
                cx.stop_propagation();
                let settled = self.settled.clone();
                self.set_text(&settled, window, cx);
            }
            _ => {}
        }
    }
}

impl Render for Field {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let FieldLook {
            width,
            unit,
            steps,
            data,
        } = self.look;
        let name = self.name;
        let focus = self.focus_handle(cx);
        // A window behind another shows no focus.
        let focused = !self.disabled && focus.is_focused(window) && window.is_window_active();
        let at_right = steps || unit.is_some();
        let field = div()
            .id(name)
            .debug_selector(move || name.to_owned())
            .relative()
            .flex()
            .items_center()
            .min_w_0()
            .map(|field| match width {
                Some(width) => field.w(px(width)),
                None => field.w_full(),
            })
            .h(px(CONTROL_MD))
            .px(px(SP_12))
            .gap(px(SP_8))
            .rounded(px(R_MD))
            .border(px(BORDER))
            .text(TEXT_MD)
            .when(data, |field| field.features(features_data()))
            .when(at_right, |field| field.justify_end());
        let unit = |ink| unit.map(|unit| div().flex_none().text_color(ink).child(unit));
        if self.disabled {
            return field
                .bg(t.bg_chrome)
                .border_color(t.border_hairline)
                .text_color(t.text_disabled)
                .child(self.settled.clone())
                .children(unit(t.text_disabled));
        }
        let strong = t.border_strong;
        // The input's own handle, once more around it: the padding is part of
        // the field as well, and Tab stops here. Not while the field has the
        // focus, or Shift-Tab would come back to it.
        let stop = !focus.is_focused(window);
        let input = self.input.clone().into_any_element();
        field
            .track_focus(&focus.tab_stop(stop))
            .cursor_text()
            .on_key_down(cx.listener(Self::on_key))
            .bg(t.bg_field)
            .map(|field| {
                if self.error.is_some() {
                    field.border_color(t.state_failed)
                } else if focused {
                    field.border_color(t.focus_ring)
                } else {
                    field
                        .border_color(t.border_control)
                        .hover(move |s| s.border_color(strong))
                }
            })
            .map(|field| {
                if at_right {
                    field.child(Snug {
                        text: self.seen.clone(),
                        input,
                    })
                } else {
                    field.child(div().flex().flex_1().min_w_0().h_full().child(input))
                }
            })
            .children(unit(t.text_tertiary))
            // A field shows its focus whichever way it came.
            .when(focused, |field| {
                field.child(focus_ring(Ring::Flush, R_MD, cx).m(px(-BORDER)))
            })
    }
}

/// An input that is as wide as its text and the caret after it, so that it
/// can stand at the right. The input itself takes all the room it gets.
struct Snug {
    text: SharedString,
    input: AnyElement,
}

impl IntoElement for Snug {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Snug {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = (text_width(&self.text, window) + px(CARET_W)).into();
        style.size.height = relative(1.).into();
        style.min_size.width = px(0.).into();
        let input = self.input.request_layout(window, cx);
        (window.request_layout(style, [input], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: gpui::Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.input.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: gpui::Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.input.paint(window, cx);
    }
}

/// A path that is not typed but chosen (§5.8): shortened in the middle, and
/// 8 px after it the button that opens the system's picker. Without a path,
/// `none` says why.
pub(crate) fn path_field(
    path: Option<&Path>,
    none: &'static str,
    choose: impl IntoElement,
    t: &Theme,
) -> Div {
    let text = match path {
        Some(path) => div()
            .min_w_0()
            .features(features_data())
            .text_color(t.text_secondary)
            .child(path_line("path", path)),
        None => div()
            .flex_none()
            .whitespace_nowrap()
            .text_color(t.text_tertiary)
            .child(none),
    };
    div()
        .flex()
        .items_center()
        .min_w_0()
        .h(px(CONTROL_MD))
        .gap(px(SP_8))
        .text(TEXT_MD)
        .child(text)
        .child(div().flex_none().child(choose))
}
