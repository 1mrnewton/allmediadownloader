//! Tooltips (§5.0): the name of an icon-only button, and the whole of a text
//! that was cut.
//!
//! gpui shows a tooltip after half a second of rest, which is the design's
//! `MS_TOOLTIP_DELAY`, takes it away as soon as the pointer leaves, and keeps
//! it inside the window. Its delay is fixed, so the token is not read here.

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Context, Div, ElementId, Pixels, SharedString, Stateful, Window, canvas, div, prelude::*,
    px,
};

use super::surface::floating;
use crate::theme::{
    FONT_UI, FeaturesExt, R_MD, SP_4, SP_8, SP_16, TEXT_SM, TOOLTIP_MAX_LINES, TOOLTIP_MAX_W,
    TextExt, Theme, features_ui,
};

/// Gives any element with an id a tooltip.
pub(crate) trait TooltipExt: StatefulInteractiveElement + Sized {
    fn tip(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.tooltip(move |_, cx| {
            let text = Some(text.clone());
            cx.new(|_| Tooltip { text }).into()
        })
    }
}
impl<E: StatefulInteractiveElement> TooltipExt for E {}

/// An action and its shortcut as a tooltip writes them: "Pause (Space)".
pub(crate) fn tip_text(action: &str, shortcut: Option<&str>) -> SharedString {
    match shortcut {
        Some(shortcut) => format!("{action} ({shortcut})").into(),
        None => action.to_owned().into(),
    }
}

/// Text of at most `lines` lines that ends in "…" when it does not fit, and
/// then has all of it in a tooltip. It needs a box of a definite width: in a
/// row, give it `flex_1()`.
pub(crate) fn cut_text(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    lines: usize,
) -> Stateful<Div> {
    let text = text.into();
    let cut = Rc::new(Cell::new(false));
    div()
        .id(id)
        .relative()
        .min_w_0()
        .text_ellipsis()
        .line_clamp(lines)
        .child(text.clone())
        .child(
            canvas(
                {
                    let (text, cut) = (text.clone(), cut.clone());
                    move |bounds, window, _| {
                        cut.set(lines_needed(text, bounds.size.width, window) > lines);
                    }
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .tooltip(move |_, cx| {
            let text = cut.get().then(|| text.clone());
            cx.new(|_| Tooltip { text }).into()
        })
}

/// How many lines `text` takes in a box of `width`, in the text style in
/// force. The text system keeps the shaped lines, so asking every frame is
/// cheap.
fn lines_needed(text: SharedString, width: Pixels, window: &Window) -> usize {
    let style = window.text_style();
    let runs = [style.to_run(text.len())];
    let size = style.font_size.to_pixels(window.rem_size());
    window
        .text_system()
        .shape_text(text, size, &runs, Some(width), None)
        .map_or(0, |lines| {
            lines
                .iter()
                .map(|line| line.wrap_boundaries().len() + 1)
                .sum()
        })
}

/// What a tooltip shows. Without a text it draws nothing: the text it stands
/// for was not cut.
struct Tooltip {
    text: Option<SharedString>,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx as &App);
        div().children(self.text.clone().map(|text| {
            // The space above clears the arrow of the pointer.
            div().pt(px(SP_16)).child(
                floating(R_MD, &t)
                    .max_w(px(TOOLTIP_MAX_W))
                    .px(px(SP_8))
                    .py(px(SP_4))
                    // A tooltip is drawn outside the window's root element,
                    // so it brings the font itself.
                    .font_family(FONT_UI)
                    .features(features_ui())
                    .text(TEXT_SM)
                    .text_color(t.text_primary)
                    .text_ellipsis()
                    .line_clamp(TOOLTIP_MAX_LINES)
                    .child(text),
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::tip_text;

    #[test]
    fn a_tooltip_names_the_action_and_its_shortcut() {
        assert_eq!(tip_text("Pause", Some("Space")), "Pause (Space)");
        assert_eq!(tip_text("Close", None), "Close");
    }
}
