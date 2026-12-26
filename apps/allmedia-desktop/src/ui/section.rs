//! The name over a group of rows in a sheet (§5.10, §5.20).

use gpui::{Div, SharedString, div, prelude::*, px};

use crate::theme::{GROUP_LABEL_H, SP_8, TEXT_SM, TEXT_SM_STRONG, TextExt, Theme};

/// The name of a group of rows, with what belongs at its right edge. It
/// begins where the content of the rows begins.
pub(crate) fn section(
    name: impl Into<SharedString>,
    right: Option<SharedString>,
    t: &Theme,
) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .h(px(GROUP_LABEL_H))
        .px(px(SP_8))
        .text_color(t.text_tertiary)
        .child(div().text(TEXT_SM_STRONG).child(name.into()))
        .children(right.map(|right| div().text(TEXT_SM).child(right)))
}
