//! The widgets of the old look. Each goes when the last region that uses it
//! is restyled.

use gpui::{
    AnyElement, Div, ElementId, Hsla, Rgba, SharedString, Stateful, Svg, div, prelude::*, px,
    relative, rgba, svg,
};

use crate::{
    assets::icon as icon_path,
    theme::{
        FileKind, accent, accent_gradient, alpha, border, border_strong, glow, surface_hover, text,
        text_secondary,
    },
};

/// An icon from `assets/icons`, tinted with `color`.
pub(crate) fn icon(name: &str, size: f32, color: impl Into<Hsla>) -> Svg {
    svg()
        .path(icon_path(name))
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// The prominent gradient button.
pub(crate) fn primary_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .h(px(44.))
        .px_5()
        .rounded_xl()
        .bg(accent_gradient())
        .shadow(glow(accent(), 0.55))
        .text_color(gpui::white())
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|s| s.opacity(0.92))
        .active(|s| s.opacity(0.8))
        .child(icon(icon_name, 16., gpui::white()))
        .child(label.into())
}

/// A quiet button with an icon and a label (toolbar actions).
pub(crate) fn ghost_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .h(px(32.))
        .px_3()
        .rounded_lg()
        .border_1()
        .border_color(border())
        .text_sm()
        .text_color(text_secondary())
        .cursor_pointer()
        .hover(|s| s.bg(surface_hover()).text_color(text()))
        .active(|s| s.opacity(0.8))
        .child(icon(icon_name, 14., text_secondary()))
        .child(label.into())
}

/// A square icon-only button (row actions). `color` tints the icon.
pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    color: impl Into<Hsla>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(30.))
        .rounded_lg()
        .cursor_pointer()
        .hover(|s| s.bg(border_strong()))
        .active(|s| s.opacity(0.7))
        .child(icon(icon_name, 15., color))
}

/// A thin rounded progress bar. `fraction` is 0.0..=1.0; `None` draws an
/// empty track (size unknown).
pub(crate) fn progress_bar(fraction: Option<f32>, fill: Option<Rgba>) -> Div {
    let track = div()
        .h(px(4.))
        .w_full()
        .rounded_full()
        .bg(rgba(0xffffff10))
        .overflow_hidden();
    let Some(f) = fraction else {
        return track;
    };
    let bar = div().h_full().w(relative(f.clamp(0.0, 1.0))).rounded_full();
    track.child(match fill {
        Some(color) => bar.bg(color),
        None => bar.bg(accent_gradient()),
    })
}

/// A small coloured dot (status, legend).
pub(crate) fn dot(color: Rgba) -> Div {
    div().size(px(6.)).flex_none().rounded_full().bg(color)
}

/// The rounded, tinted square with a file-type icon at the start of a row.
pub(crate) fn file_tile(kind: FileKind) -> AnyElement {
    let color = kind.color();
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(40.))
        .rounded_xl()
        .bg(alpha(color, 0.12))
        .border_1()
        .border_color(alpha(color, 0.18))
        .child(icon(kind.icon(), 19., color))
        .into_any_element()
}
