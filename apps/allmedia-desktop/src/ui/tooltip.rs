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
    AnyElement, App, Bounds, Context, Div, Element, ElementId, FontFeatures, GlobalElementId,
    HitboxBehavior, HitboxId, InspectorElementId, LayoutId, Pixels, SharedString, Stateful,
    TextAlign, Window, WrapBoundary, WrappedLine, canvas, div, prelude::*, px,
};

use super::surface::floating;
use crate::theme::{
    FONT_UI, FeaturesExt, R_MD, SP_4, SP_8, SP_16, TEXT_FIT_SLACK, TEXT_SM, TOOLTIP_MAX_LINES,
    TOOLTIP_MAX_W, TextExt, Theme, features_ui,
};

/// Gives any element with an id a tooltip.
pub(crate) trait TooltipExt: StatefulInteractiveElement + ParentElement + Sized {
    /// What a control does.
    fn tip(self, text: impl Into<SharedString>) -> Self {
        self.tip_in(features_ui(), text)
    }

    /// The whole of a text of this kind (§3.2): a tooltip looks like the text
    /// it stands for. A name has `features_name()`, a link or a path has
    /// `features_data()`.
    fn tip_in(self, kind: FontFeatures, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        with_tooltip(self, move || Some((text.clone(), kind.clone())))
    }
}
impl<E: StatefulInteractiveElement + ParentElement> TooltipExt for E {}

/// The place on screen of the element a tooltip belongs to, as it was drawn
/// last. A tooltip outlives the frame that made it, so the two share this.
type Source = Rc<Cell<Option<HitboxId>>>;

/// Adds a tooltip with what `text` gives when it opens, if it gives anything,
/// set with these features.
fn with_tooltip<E>(
    element: E,
    text: impl Fn() -> Option<(SharedString, FontFeatures)> + 'static,
) -> E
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
/// then has all of it in a tooltip, where a name looks like a name too. It
/// needs a box of a definite width: in a row, give it `flex_1()`.
pub(crate) fn cut_text(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    lines: usize,
) -> Stateful<Div> {
    let text = text.into();
    let cut = Cut::default();
    let line = fitted(text.clone(), lines, cut.clone()).id(id).min_w_0();
    with_tooltip(line, move || Some((text.clone(), cut.borrow().clone()?)))
}

/// All of a text, on as many lines as it takes.
pub(crate) fn whole_text(text: impl Into<SharedString>) -> Div {
    fitted(text.into(), usize::MAX, Cut::default())
}

/// The features of a text that was cut as it was drawn last. `None` if it was
/// not.
type Cut = Rc<RefCell<Option<FontFeatures>>>;

/// Text of at most `lines` lines, ended by "…" where it does not fit. `cut`
/// tells whether that was needed.
///
/// gpui's own `text_ellipsis()` is not used: once it has cut a text for a
/// narrow box, it cannot draw more of it when the same layout pass settles on
/// a wider one, and the text then ends early and without the "…". So the
/// whole text only takes the room, unseen, and what fits is worked out when
/// the size is final.
fn fitted(text: SharedString, lines: usize, cut: Cut) -> Div {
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
            let width = bounds.size.width.ceil() * TEXT_FIT_SLACK;
            let count = |text| line_count(&shape(text, width, window));
            let mut text = text.clone();
            if lines > 1 {
                let joined = with_whole_words(&text, |text| {
                    line_starts(&shape(text.clone(), width, window))
                });
                // Room was made for the text as gpui wraps it.
                if count(joined.clone()) <= count(text.clone()) {
                    text = joined;
                }
            }
            let shown = fit(&text, |text| count(text) <= lines);
            let features = || window.text_style().font_features;
            *cut.borrow_mut() = (shown != text).then(features);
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

/// Where in the text each line begins that gpui made by wrapping.
fn line_starts(lines: &[WrappedLine]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut before = 0;
    for line in lines {
        let glyph = |at: &WrapBoundary| line.runs().get(at.run_ix)?.glyphs.get(at.glyph_ix);
        let wraps = line.wrap_boundaries().iter().filter_map(glyph);
        starts.extend(wraps.map(|glyph| before + glyph.index));
        // The line break itself is in neither line.
        before += line.text.len() + 1;
    }
    starts
}

/// The text with a line break before each word that would be torn apart.
/// `starts` gives where the lines of a text begin.
///
/// To gpui the curved apostrophe and the closing marks are no part of a word,
/// so it takes "isn" for a word and begins a line with "’t". A character that
/// joins words is none to it either, and would be torn off in the same way.
fn with_whole_words(
    text: &SharedString,
    starts: impl Fn(&SharedString) -> Vec<usize>,
) -> SharedString {
    let mut text = text.clone();
    // Each round takes one space away, so there is an end to it.
    while let Some(space) = starts(&text)
        .into_iter()
        .find_map(|at| space_before_torn(&text, at))
    {
        text = format!("{}\n{}", &text[..space], &text[space + 1..]).into();
    }
    text
}

/// The space before the word that a line beginning at `at` tears apart, if it
/// does. A word that has a line to itself has none.
fn space_before_torn(text: &str, at: usize) -> Option<usize> {
    const NEVER_FIRST: [char; 7] = ['’', '”', ')', ';', '!', '?', '…'];
    let (before, after) = text.split_at(at);
    if !after.starts_with(NEVER_FIRST) || before.ends_with(char::is_whitespace) {
        return None;
    }
    let space = before.rfind(char::is_whitespace)?;
    text[space..].starts_with(' ').then_some(space)
}

/// What a tooltip shows. Without a text it draws nothing: the text it stands
/// for was not cut.
struct Tooltip {
    text: Option<(SharedString, FontFeatures)>,
    source: Source,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx as &App);
        div().children(self.text.clone().map(|(text, features)| {
            // The space above clears the arrow of the pointer.
            let card = div().pt(px(SP_16)).child(
                floating(R_MD, &t)
                    .max_w(px(TOOLTIP_MAX_W))
                    .px(px(SP_8))
                    .py(px(SP_4))
                    // A tooltip is drawn outside the window's root element,
                    // so it brings the font itself.
                    .font_family(FONT_UI)
                    .features(features.clone())
                    .text(TEXT_SM)
                    .text_color(t.text_primary)
                    .debug_selector(|| format!("tip {text}"))
                    .child(
                        fitted(text, TOOLTIP_MAX_LINES, Cut::default())
                            .debug_selector(|| format!("tip in {features:?}")),
                    ),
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
    use std::{path::Path, time::Duration};

    use gpui::{Modifiers, TestAppContext};

    use super::*;
    use crate::{
        theme::{features_columns, features_data, features_name},
        ui::path_line,
    };

    /// Texts of each kind, one below the other, too long for their room.
    struct Kinds;

    impl Render for Kinds {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let line = |name: &'static str| {
                div()
                    .debug_selector(move || name.into())
                    .w(px(80.))
                    .h(px(20.))
            };
            let path = Path::new("/a folder/a folder in it/another folder/a-b-c.zip");
            let name = "a name that is too long for its room";
            div()
                .features(features_ui())
                .child(line("control").child(div().id("control").size_full().tip("Pause")))
                .child(
                    line("data").child(
                        div()
                            .id("data")
                            .size_full()
                            .tip_in(features_data(), "a.example/a-b-c"),
                    ),
                )
                .child(
                    line("path")
                        .features(features_columns())
                        .child(path_line("path", path)),
                )
                .child(
                    line("name")
                        .features(features_name())
                        .child(cut_text("name", name, 1)),
                )
        }
    }

    #[gpui::test]
    fn a_tooltip_looks_like_the_text_it_stands_for(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::dark()));
        let (_, cx) = cx.add_window_view(|_, _| Kinds);
        for (name, kind) in [
            ("control", features_ui()),
            ("data", features_data()),
            ("path", features_columns()),
            ("name", features_name()),
        ] {
            let at = cx.debug_bounds(name).unwrap().center();
            cx.simulate_mouse_move(at, None, Modifiers::default());
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            let tip: &'static str = format!("tip in {kind:?}").leak();
            assert!(cx.debug_bounds(tip).is_some(), "{name}");
        }
    }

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

    #[gpui::test]
    fn no_line_begins_inside_a_word(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        for text in [
            "The app was opened with something that isn’t a web or magnet link.",
            "Remove “a long name of a film.mp4”? The file isn’t at this link any more (404).",
            "They’re gone; it’s over!",
        ] {
            let text = SharedString::from(text);
            // From less than any word has to all in one line.
            for width in 10..800 {
                cx.update(|window, _| {
                    let shape = |text: &SharedString| shape(text.clone(), px(width as f32), window);
                    let joined = with_whole_words(&text, |text| line_starts(&shape(text)));
                    // The words are the same, and so is their order.
                    assert_eq!(joined.replace('\n', " "), text.as_ref());
                    let lines = shape(&joined);
                    let starts = line_starts(&lines);
                    assert_eq!(starts.len() + lines.len(), line_count(&lines));
                    for at in starts {
                        let (before, after) = joined.split_at(at);
                        let word = before.rsplit([' ', '\n']).next().unwrap();
                        let is_alone = before.len() == word.len()
                            || before[..before.len() - word.len()].ends_with('\n');
                        assert!(
                            word.is_empty() || is_alone || !after.starts_with(['’', '”', ')']),
                            "{before}|{after}"
                        );
                    }
                });
            }
        }
        // The case that was seen: the break is put before the whole word.
        let text = SharedString::from("something that isn’t a link");
        let at_the_apostrophe = |text: &SharedString| match text.find('\n') {
            None => vec![text.find('’').unwrap()],
            Some(_) => Vec::new(),
        };
        let joined = with_whole_words(&text, at_the_apostrophe);
        assert_eq!(joined, "something that\nisn’t a link");
    }

    #[test]
    fn a_tooltip_names_the_action_and_its_shortcut() {
        assert_eq!(tip_text("Pause", Some("Space")), "Pause (Space)");
        assert_eq!(tip_text("Close", None), "Close");
    }
}
