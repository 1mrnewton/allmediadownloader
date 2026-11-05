//! Colours and the few shared widgets (buttons, progress bar).

use gpui::{
    Div, ElementId, Hsla, Rgba, SharedString, Stateful, div, prelude::*, px, relative, rgb,
};

pub(crate) fn bg() -> Rgba {
    rgb(0x1b1c1f)
}
pub(crate) fn panel() -> Rgba {
    rgb(0x24262b)
}
pub(crate) fn raised() -> Rgba {
    rgb(0x2f3238)
}
pub(crate) fn border() -> Rgba {
    rgb(0x383b42)
}
pub(crate) fn text() -> Rgba {
    rgb(0xe8e9ec)
}
pub(crate) fn muted() -> Rgba {
    rgb(0x9a9da6)
}
pub(crate) fn accent() -> Rgba {
    rgb(0x4f8cff)
}
pub(crate) fn green() -> Rgba {
    rgb(0x3fb950)
}
pub(crate) fn red() -> Rgba {
    rgb(0xf0605a)
}
pub(crate) fn yellow() -> Rgba {
    rgb(0xd8a32a)
}

pub(crate) fn placeholder() -> Hsla {
    Hsla::from(muted()).opacity(0.7)
}

fn button_base(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .cursor_pointer()
        .active(|s| s.opacity(0.8))
        .child(label.into())
}

/// A text button. Attach `.on_click(...)` at the call site. (gpui allows one
/// `.hover()` per element, so variants don't layer on each other.)
pub(crate) fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button_base(id, label)
        .bg(raised())
        .border_color(border())
        .text_color(text())
        .hover(|s| s.bg(border()))
}

/// The prominent variant.
pub(crate) fn primary_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    button_base(id, label)
        .bg(accent())
        .border_color(accent())
        .text_color(gpui::white())
        .hover(|s| s.opacity(0.9))
}

/// A small icon-sized button for list rows.
pub(crate) fn row_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .w(px(26.))
        .h(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .text_color(muted())
        .cursor_pointer()
        .hover(|s| s.bg(raised()).text_color(text()))
        .child(label.into())
}

/// A horizontal bar; `fraction` is 0.0..=1.0, `None` = unknown size.
pub(crate) fn progress_bar(fraction: Option<f32>, color: Rgba) -> Div {
    let track = div()
        .h(px(6.))
        .w_full()
        .rounded_full()
        .bg(raised())
        .overflow_hidden();
    match fraction {
        Some(f) => track.child(
            div()
                .h_full()
                .w(relative(f.clamp(0.0, 1.0)))
                .rounded_full()
                .bg(color),
        ),
        None => track,
    }
}
