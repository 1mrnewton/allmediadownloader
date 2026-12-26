//! The pieces of this sheet that no other window has. All the rest is in
//! [`crate::ui`].

use std::{cell::Cell, rc::Rc};

use gpui::{
    Div, Hsla, IntoElement, Pixels, ScrollHandle, SharedString, Stateful, canvas, div, prelude::*,
    px,
};

use super::names;
use crate::{
    theme::{CONTROL_SM, FeaturesExt, MARK, R_MD, TEXT_MD, TextExt, Theme, features_name},
    ui::{fitted_line, mark},
};

/// The hover group of the arrow.
const ARROW: &str = "torrent-arrow";

/// The arrow that opens and closes a folder. A press on it is not a press on
/// the row. The 12 px glyph begins where the row's content does, and its 24 px
/// square reaches out of that evenly.
pub(super) fn arrow(open: bool, t: &Theme) -> Stateful<Div> {
    let glyph = if open {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let around = (CONTROL_SM - MARK) / 2.;
    let (hover, pressed, strong) = (t.fill_hover, t.fill_pressed, t.text_primary);
    div()
        .id("arrow")
        .group(ARROW)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(CONTROL_SM))
        .ml(px(-around))
        .mr(px(around))
        .rounded(px(R_MD))
        .block_mouse_except_scroll()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(mark(glyph, t.text_secondary).group_hover(ARROW, move |s| s.text_color(strong)))
}

/// A name on one line, cut in the middle where it does not fit, and then
/// whole in a tooltip. It takes the room its row has left.
pub(super) fn name_line(name: SharedString, ink: Hsla) -> Div {
    let line = fitted_line("name", name.clone(), name.clone(), move |fits| {
        names::middle(&name, fits)
    });
    div()
        .flex_1()
        .min_w_0()
        .text(TEXT_MD)
        .text_color(ink)
        .features(features_name())
        .child(line)
}

/// The top of a group of rows in a body that scrolls, as if it were not
/// scrolled.
pub(super) type Place = Rc<Cell<Pixels>>;

/// An unseen child that notes where the group it stands in begins.
pub(super) fn place(group: &Place, scroll: &ScrollHandle) -> impl IntoElement + use<> {
    let (group, scroll) = (group.clone(), scroll.clone());
    canvas(
        move |bounds, _, _| group.set(bounds.top() - scroll.bounds().top() - scroll.offset().y),
        |_, (), _, _| (),
    )
    .absolute()
    .inset_0()
}
