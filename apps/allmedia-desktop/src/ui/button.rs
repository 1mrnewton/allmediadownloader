//! Buttons. A caller adds `on_click`; a disabled button is given none.

use gpui::{Div, ElementId, SharedString, Stateful, div, prelude::*, px};

use super::icon;
use crate::theme::{
    BORDER, BUTTON_PRIMARY_MIN_W, CONTROL_LG, CONTROL_SM, R_MD, SP_8, SP_16, TEXT_MD_HEAVY,
    TEXT_SM_STRONG, TextExt, Theme,
};

/// The hover group of an icon button, so its glyph can follow the hover.
const ICON_BUTTON: &str = "icon-button";

/// The one primary button of a region. Disabled, it has no fill.
pub(crate) fn primary_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    t: &Theme,
) -> Stateful<Div> {
    let (hover, pressed) = (t.accent_hover, t.accent_pressed);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(CONTROL_LG))
        .min_w(px(BUTTON_PRIMARY_MIN_W))
        .px(px(SP_16))
        .rounded(px(R_MD))
        .border(px(BORDER))
        .text(TEXT_MD_HEAVY)
        .map(|button| {
            if enabled {
                button
                    .bg(t.accent)
                    .border_color(t.accent)
                    .text_color(t.text_on_accent)
                    .hover(move |s| s.bg(hover).border_color(hover))
                    .active(move |s| s.bg(pressed).border_color(pressed))
            } else {
                button
                    .border_color(t.border_hairline)
                    .text_color(t.text_disabled)
            }
        })
        .child(label.into())
}

/// A small secondary button with a word on it.
pub(crate) fn small_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    t: &Theme,
) -> Stateful<Div> {
    let (hover, pressed, strong) = (t.fill_hover, t.fill_pressed, t.border_strong);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(CONTROL_SM))
        .px(px(SP_8))
        .rounded(px(R_MD))
        .border(px(BORDER))
        .border_color(t.border_control)
        .text(TEXT_SM_STRONG)
        .text_color(t.text_primary)
        .hover(move |s| s.bg(hover).border_color(strong))
        .active(move |s| s.bg(pressed).border_color(strong))
        .child(label.into())
}

/// A square button holding one 16 px icon. `size` is a control height.
pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    size: f32,
    enabled: bool,
    t: &Theme,
) -> Stateful<Div> {
    let (hover, pressed, primary) = (t.fill_hover, t.fill_pressed, t.text_primary);
    let button = div()
        .id(id)
        .group(ICON_BUTTON)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(R_MD));
    if !enabled {
        return button.child(icon(icon_name, t.text_disabled));
    }
    button
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(
            icon(icon_name, t.text_secondary)
                .group_hover(ICON_BUTTON, move |s| s.text_color(primary)),
        )
}
