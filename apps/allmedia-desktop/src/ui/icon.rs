//! Icons by name. One helper draws them all, at one of two sizes.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, ElementId, Hsla, Svg, Transformation, percentage, prelude::*, px, svg,
};

use crate::{
    assets,
    theme::{ICON, MARK, MS_SPINNER},
};

/// A glyph from the icon set, tinted with `color`. A name the set does not
/// hold yet draws nothing.
fn glyph(name: &str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(assets::icon(name))
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// A 16 px icon: navigation, actions, file types.
pub(crate) fn icon(name: &str, color: Hsla) -> Svg {
    glyph(name, ICON, color)
}

/// A 12 px state mark.
pub(crate) fn mark(name: &str, color: Hsla) -> Svg {
    glyph(name, MARK, color)
}

/// The turning mark of a state that works without a number to show. It
/// turns at a steady rate, one turn in `MS_SPINNER`.
pub(crate) fn spinner(id: impl Into<ElementId>, color: Hsla) -> impl IntoElement {
    mark("mark-spinner", color).with_animation(
        id,
        Animation::new(Duration::from_millis(MS_SPINNER)).repeat(),
        |mark, turn| mark.with_transformation(Transformation::rotate(percentage(turn))),
    )
}
