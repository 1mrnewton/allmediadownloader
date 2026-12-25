//! Tooltips (§5.0): the name of an icon-only button, and the whole of a text
//! that was cut.
//!
//! gpui shows a tooltip after half a second of rest, which is the design's
//! `MS_TOOLTIP_DELAY`, takes it away as soon as the pointer leaves, and keeps
//! it inside the window. Its delay is fixed, so the token is not read here.
//! What gpui does not do is notice that a menu or a dialog has opened over
//! the element under a resting pointer: [`Uncovered`] does.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{
    AnyElement, App, Bounds, Context, Div, Element, ElementId, GlobalElementId, HitboxBehavior,
    HitboxId, InspectorElementId, LayoutId, Pixels, SharedString, Stateful, TextAlign, Window,
    WrappedLine, canvas, div, prelude::*, px,
};

use super::surface::floating;
use crate::theme::{
    FONT_UI, FeaturesExt, R_MD, SP_4, SP_8, SP_16, TEXT_SM, TOOLTIP_MAX_LINES, TOOLTIP_MAX_W,
    TextExt, Theme, features_ui,
};

/// Gives any element with an id a tooltip.
pub(crate) trait TooltipExt: StatefulInteractiveElement + ParentElement + Sized {
    fn tip(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        with_tooltip(self, move || Some(text.clone()))
    }
}
impl<E: StatefulInteractiveElement + ParentElement> TooltipExt for E {}

/// The place on screen of the element a tooltip belongs to, as it was drawn
/// last. A tooltip outlives the frame that made it, so the two share this.
type Source = Rc<Cell<Option<HitboxId>>>;

/// Adds a tooltip with what `text` gives when it opens, if it gives anything.
fn with_tooltip<E>(element: E, text: impl Fn() -> Option<SharedString> + 'static) -> E
where
    E: StatefulInteractiveElement + ParentElement,
{
    let source: Rc<RefCell<Source>> = Rc::default();
    let found = source.clone();
    let place = canvas(
        move |bounds, window, _| {
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            let kept = window.with_global_id("tooltip".into(), |id, window| {
                window.with_element_state(id, |kept: Option<Source>, _| {
                    let kept = kept.unwrap_or_default();
                    (kept.clone(), kept)
                })
            });
            kept.set(Some(hitbox.id));
            *found.borrow_mut() = kept;
        },
        |_, (), _, _| (),
    );
    element
        .child(place.absolute().inset_0())
        .tooltip(move |_, cx| {
            let (text, source) = (text(), source.borrow().clone());
            cx.new(|_| Tooltip { text, source }).into()
        })
}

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
    let line = fitted(text.clone(), lines, cut.clone()).id(id).min_w_0();
    with_tooltip(line, move || cut.get().then(|| text.clone()))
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
/// for was not cut.
struct Tooltip {
    text: Option<SharedString>,
    source: Source,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx as &App);
        div().children(self.text.clone().map(|text| {
            // The space above clears the arrow of the pointer.
            let card = div().pt(px(SP_16)).child(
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
            );
            Uncovered {
                child: card.into_any_element(),
                source: self.source.clone(),
            }
        }))
    }
}

/// Draws its child only while the pointer really is on `source`, with
/// nothing over it. That is known when a frame is painted, not earlier.
struct Uncovered {
    child: AnyElement,
    source: Source,
}

impl IntoElement for Uncovered {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Uncovered {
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
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.source.get().is_some_and(|id| id.is_hovered(window)) {
            self.child.paint(window, cx);
        }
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
