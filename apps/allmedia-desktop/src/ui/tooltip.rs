//! Tooltips (§5.0): the name of an icon-only button, and the whole of a text
//! that was cut.
//!
//! gpui shows a tooltip after half a second of rest, which is the design's
//! `MS_TOOLTIP_DELAY`, takes it away as soon as the pointer leaves, and keeps
//! it inside the window. Its delay is fixed, so the token is not read here.

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Context, Div, ElementId, Pixels, SharedString, Stateful, TextAlign, Window, WrappedLine,
    canvas, div, prelude::*, px,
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
    fitted(text.clone(), lines, cut.clone())
        .id(id)
        .min_w_0()
        .tooltip(move |_, cx| {
            let text = cut.get().then(|| text.clone());
            cx.new(|_| Tooltip { text }).into()
        })
}

/// See [`fitted`].
const WIDTH_SLACK: f32 = 1.001;

/// Text of at most `lines` lines, ended by "…" where it does not fit. `cut`
/// is set to whether that was needed.
///
/// gpui's own `text_ellipsis()` is not used: once it has cut a text for a
/// narrow box, it cannot draw more of it when the same layout pass settles on
/// a wider one, and the text then ends early and without the "…". So the
/// whole text only takes the room, unseen, and what fits is worked out when
/// the size is final.
fn fitted(text: SharedString, lines: usize, cut: Rc<Cell<bool>>) -> Div {
    let whole = div().invisible().line_clamp(lines).child(text.clone());
    // While painting, because only then the text style of the parents holds.
    let drawn = canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            // A hair more than the box. Layout rounds sizes, and a text must
            // not be cut for that. It also keeps these lines apart from those
            // of `whole`: gpui keeps shaped lines by their width and forgets
            // that they were clamped, so at the same width the line count
            // would never be over `lines`.
            let width = bounds.size.width.ceil() * WIDTH_SLACK;
            let fits = |text| line_count(&shape(text, width, window)) <= lines;
            let shown = fit(&text, fits);
            cut.set(shown != text);
            let line_height = window.line_height();
            let mut origin = bounds.origin;
            for line in shape(shown, width, window) {
                // Failing to draw one glyph is no reason to stop.
                let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
                origin.y += line.size(line_height).height;
            }
        },
    );
    div()
        .relative()
        .child(whole)
        .child(drawn.absolute().inset_0())
}

/// The whole text when it fits, else the longest beginning that fits with a
/// "…" behind it.
fn fit(text: &SharedString, fits: impl Fn(SharedString) -> bool) -> SharedString {
    if fits(text.clone()) {
        return text.clone();
    }
    let ends: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
    let short = |end: usize| SharedString::from(format!("{}…", text[..end].trim_end()));
    let fitting = ends.partition_point(|&end| fits(short(end)));
    short(ends.get(fitting.saturating_sub(1)).copied().unwrap_or(0))
}

/// `text` in lines no wider than `width`, in the text style in force. The
/// text system keeps the shaped lines, so asking every frame is cheap.
fn shape(text: SharedString, width: Pixels, window: &Window) -> Vec<WrappedLine> {
    let style = window.text_style();
    let runs = [style.to_run(text.len())];
    let size = style.font_size.to_pixels(window.rem_size());
    window
        .text_system()
        .shape_text(text, size, &runs, Some(width), None)
        .map_or_else(|_| Vec::new(), |lines| lines.into_vec())
}

fn line_count(lines: &[WrappedLine]) -> usize {
    lines
        .iter()
        .map(|line| line.wrap_boundaries().len() + 1)
        .sum()
}

/// What a tooltip shows. Without a text it draws nothing: the text it stands
/// for was not cut. It draws nothing while a menu is open either, which is
/// what a press on the button under the pointer may just have done.
struct Tooltip {
    text: Option<SharedString>,
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx as &App);
        let menu = window
            .context_stack()
            .iter()
            .any(|context| context.contains(super::focus::MENU));
        let text = self.text.clone().filter(|_| !menu);
        div().children(text.map(|text| {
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
                    .child(fitted(text, TOOLTIP_MAX_LINES, Rc::default())),
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{fit, tip_text};

    #[test]
    fn a_text_is_cut_only_when_it_does_not_fit() {
        let room = |chars: usize| move |text: gpui::SharedString| text.chars().count() <= chars;
        let text = "Déjà vu".into();
        assert_eq!(fit(&text, room(7)), "Déjà vu");
        assert_eq!(fit(&text, room(6)), "Déjà…");
        assert_eq!(fit(&text, room(5)), "Déjà…");
        assert_eq!(fit(&text, room(3)), "Dé…");
        assert_eq!(fit(&text, room(1)), "…");
        assert_eq!(fit(&text, room(0)), "…");
    }

    #[test]
    fn a_tooltip_names_the_action_and_its_shortcut() {
        assert_eq!(tip_text("Pause", Some("Space")), "Pause (Space)");
        assert_eq!(tip_text("Close", None), "Close");
    }
}
