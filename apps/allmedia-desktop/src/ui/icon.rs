//! Icons by name. One helper draws them all, at one of two sizes.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, ElementId, Hsla, Svg, Transformation, Window, percentage,
    prelude::*, px, svg,
};

use crate::{
    assets,
    theme::{ICON, MARK, MS_SPINNER, ReduceMotion},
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
/// turns at a steady rate, one turn in `MS_SPINNER`, and stands still when
/// motion is reduced.
pub(crate) fn spinner(id: impl Into<ElementId>, color: Hsla) -> impl IntoElement {
    Spinner {
        id: id.into(),
        color,
    }
}

#[derive(IntoElement)]
struct Spinner {
    id: ElementId,
    color: Hsla,
}

impl RenderOnce for Spinner {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let mark = mark("mark-spinner", self.color);
        if ReduceMotion::is_on(cx) {
            return mark.into_any_element();
        }
        mark.with_animation(
            self.id,
            Animation::new(Duration::from_millis(MS_SPINNER)).repeat(),
            |mark, turn| mark.with_transformation(Transformation::rotate(percentage(turn))),
        )
        .into_any_element()
    }
}
