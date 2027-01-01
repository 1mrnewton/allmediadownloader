//! A line of text that says as much as there is room for. How much that is
//! is known only when the line has been laid out, so the words are chosen
//! then. What was left out is in the tooltip.

use std::path::Path;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, Font, FontFeatures,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels, ShapedLine, SharedString,
    Style, TextRun, Window, div, prelude::*, px, size,
};

use super::tooltip::TooltipExt;
use crate::{
    format, paths,
    theme::{TEXT_FIT_SLACK, features_data},
};

/// Says whether a line fits.
pub(crate) type Fits<'a> = &'a dyn Fn(&str) -> bool;

pub(crate) struct Fitted {
    id: &'static str,
    /// For the tooltip.
    whole: SharedString,
    /// What it says with all the room it can use.
    longest: SharedString,
    /// Of a sentence with a path in it: how long the words before the path
    /// are, and what can stand after it.
    around: (usize, Vec<&'static str>),
    best: Box<dyn Fn(Fits) -> String>,
    has_tip: bool,
    line: Option<ShapedLine>,
    tip: Option<AnyElement>,
}

/// A line about `whole`. With all the room it can use it says `longest`, and
/// in less what `best` makes of it.
pub(crate) fn fitted_line(
    id: &'static str,
    whole: impl Into<SharedString>,
    longest: impl Into<SharedString>,
    best: impl Fn(Fits) -> String + 'static,
) -> Fitted {
    Fitted {
        id,
        whole: whole.into(),
        longest: longest.into(),
        around: (0, Vec::new()),
        best: Box::new(best),
        has_tip: true,
        line: None,
        tip: None,
    }
}

/// A path, shortened in the middle.
pub(crate) fn path_line(id: &'static str, path: &Path) -> Fitted {
    let whole = paths::shown(path);
    let longest = format::middle(&whole);
    fitted_line(id, whole.clone(), longest, move |fits| {
        short_path(&whole, fits)
    })
}

/// A sentence with a path in it, which is given as it is shown. The path alone
/// is shortened, as in [`path_line`], and set like one (§3.2). The words around it
/// are set as the place they are in says.
///
/// `ends` is what can stand after the path, the longest first. A shorter one is
/// taken where the longer leaves no room for the last part of the path.
pub(crate) fn path_sentence(
    id: &'static str,
    before: impl Into<String>,
    path: String,
    ends: &[&'static str],
) -> Fitted {
    let (before, ends) = (before.into(), ends.to_vec());
    let end = ends.first().copied().unwrap_or_default();
    let whole = format!("{before}{path}{end}");
    let longest = format!("{before}{}{end}", format::middle(&path));
    let around = (before.len(), ends.clone());
    let mut line = fitted_line(id, whole, longest, move |fits| {
        short_sentence(&before, &path, &ends, fits)
    });
    line.around = around;
    line
}

/// The ways to write a path that have all of its last part, the longest first:
/// as everywhere in the app, its last two parts, its last.
fn with_its_name(whole: &str) -> Vec<String> {
    let stroke = if whole.contains('/') { '/' } else { '\\' };
    let parts: Vec<_> = whole
        .split(stroke)
        .filter(|part| !part.is_empty())
        .collect();
    let last = |count: usize| {
        let from = parts.len().checked_sub(count).filter(|from| *from > 0)?;
        let end = parts[from..].join(&stroke.to_string());
        Some(format!("…{stroke}{end}"))
    };
    let name = parts.last().copied().unwrap_or(whole).to_owned();
    let ways = [Some(format::middle(whole)), last(2), last(1), Some(name)];
    ways.into_iter().flatten().collect()
}

/// A path as everywhere in the app, and where that is too long only its last
/// two parts, or its last. The end of a path says the most.
fn short_path(whole: &str, fits: impl Fn(&str) -> bool) -> String {
    let ways = with_its_name(whole);
    if let Some(way) = ways.iter().find(|way| fits(way)) {
        return way.clone();
    }
    // One long name: its beginning.
    let name = ways.last().map_or(whole, String::as_str);
    let ends = name.char_indices().map(|(at, _)| at).rev();
    ends.map(|end| format!("{}…", name[..end].trim_end()))
        .find(|line| fits(line))
        .unwrap_or_else(|| "…".to_owned())
}

/// A sentence with a path in it, in the room there is: the longest end that
/// leaves the last part of the path whole, or else the shortest.
fn short_sentence(before: &str, path: &str, ends: &[&str], fits: impl Fn(&str) -> bool) -> String {
    let said = |path: &str, end: &str| format!("{before}{path}{end}");
    let ways = with_its_name(path);
    for end in ends {
        if let Some(way) = ways.iter().find(|way| fits(&said(way, end))) {
            return said(way, end);
        }
    }
    let end = ends.last().copied().unwrap_or_default();
    said(&short_path(path, |path| fits(&said(path, end))), end)
}

/// A text as it is drawn on one line. A folder and a name may have a line
/// break in them, and gpui shapes no line that has one.
fn on_one_line(text: SharedString) -> SharedString {
    const BREAKS: [char; 2] = ['\n', '\r'];
    if text.contains(BREAKS) {
        text.replace(BREAKS, " ").into()
    } else {
        text
    }
}

/// A line of text in the style that holds where this is called: only while
/// elements are laid out or painted. A path between the words before and after
/// it, which are this long, is a machine string, and they are not.
fn shape(text: SharedString, around: (usize, usize), window: &Window) -> ShapedLine {
    let text = on_one_line(text);
    let style = window.text_style();
    let run = |len: usize, features: FontFeatures| TextRun {
        len,
        font: Font {
            features,
            ..style.font()
        },
        color: style.color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let (before, after) = around;
    let runs = if around == (0, 0) {
        vec![run(text.len(), style.font_features.clone())]
    } else {
        let path = text.len() - before - after;
        vec![
            run(before, style.font_features.clone()),
            run(path, features_data()),
            run(after, style.font_features.clone()),
        ]
    };
    let size = style.font_size.to_pixels(window.rem_size());
    window.text_system().shape_line(text, size, &runs, None)
}

/// How wide a line of text is, in the same style.
pub(super) fn text_width(text: &SharedString, window: &Window) -> Pixels {
    shape(text.clone(), (0, 0), window).width
}

impl Fitted {
    /// For a line in something that has the tooltip for it.
    pub(crate) fn without_tip(mut self) -> Self {
        self.has_tip = false;
        self
    }

    fn shape(&self, text: SharedString, window: &Window) -> ShapedLine {
        let (before, ends) = &self.around;
        let end = ends.iter().find(|end| text.ends_with(**end));
        let around = (*before, end.map_or(0, |end| end.len()));
        shape(text, around, window)
    }
}

impl IntoElement for Fitted {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Fitted {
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
        _: &mut App,
    ) -> (LayoutId, ()) {
        let wanted = size(
            self.shape(self.longest.clone(), window).width.ceil(),
            window.line_height(),
        );
        let mut style = Style::default();
        style.min_size.width = px(0.).into();
        let layout = window.request_measured_layout(style, move |known, room, _, _| {
            let width = known.width.unwrap_or(match room.width {
                AvailableSpace::Definite(room) => wanted.width.min(room),
                AvailableSpace::MinContent => px(0.),
                AvailableSpace::MaxContent => wanted.width,
            });
            size(width, wanted.height)
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // Layout rounds sizes, and a text must not be cut for that.
        let room = bounds.size.width.ceil() * TEXT_FIT_SLACK;
        let text: SharedString =
            (self.best)(&|line| self.shape(line.to_owned().into(), window).width <= room).into();
        let text = on_one_line(text);
        if text != self.whole {
            let mut tip = div()
                .id(self.id)
                .debug_selector(|| format!("{}: {text}", self.id))
                .size_full()
                .when(self.has_tip, |line| {
                    line.tip_in(window.text_style().font_features, self.whole.clone())
                })
                .into_any_element();
            tip.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
            self.tip = Some(tip);
        }
        self.line = Some(self.shape(text, window));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(line) = &self.line {
            // Failing to draw one glyph is no reason to stop.
            let _ = line.paint(bounds.origin, window.line_height(), window, cx);
        }
        if let Some(tip) = &mut self.tip {
            tip.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_keeps_its_end_when_it_is_shortened() {
        let path = "/Volumes/Media Archive/Conference recordings/2026/Keynotes";
        let line = |room: usize| short_path(path, |line| line.chars().count() <= room);
        assert_eq!(line(99), "/Volumes/…/2026/Keynotes");
        assert_eq!(line(24), "/Volumes/…/2026/Keynotes");
        assert_eq!(line(23), "…/2026/Keynotes");
        assert_eq!(line(14), "…/Keynotes");
        assert_eq!(line(9), "Keynotes");
        assert_eq!(line(7), "Keynot…");
        assert_eq!(line(4), "Key…");
        assert_eq!(line(0), "…");
    }

    #[test]
    fn a_sentence_is_shortened_before_the_name_in_it() {
        let path = "~/Films/Accra/Festivals";
        let ends = [". Choose another one.", "."];
        let line = |room: usize| {
            short_sentence("Can’t write to ", path, &ends, |line| {
                line.chars().count() <= room
            })
        };
        for (room, said) in [
            (99, "~/…/Accra/Festivals. Choose another one."),
            (54, "…/Accra/Festivals. Choose another one."),
            (45, "Festivals. Choose another one."),
            (44, "~/…/Accra/Festivals."),
            (30, "…/Festivals."),
            (25, "Festivals."),
            (24, "Festiva…."),
            (0, "…."),
        ] {
            assert_eq!(line(room), format!("Can’t write to {said}"), "{room}");
        }
        let plain = short_sentence("Saved to ", path, &["."], |_| false);
        assert_eq!(plain, "Saved to ….");
    }

    #[test]
    fn a_line_break_is_drawn_as_a_space() {
        let drawn = |text: &'static str| on_one_line(text.into());
        assert_eq!(drawn("/downloads/a\nb"), "/downloads/a b");
        assert_eq!(drawn("a\r\nb"), "a  b");
        assert_eq!(drawn("a b"), "a b");
    }

    #[test]
    fn a_short_path_and_a_windows_path_are_shortened_as_well() {
        let line = |path: &str, room: usize| short_path(path, |line| line.chars().count() <= room);
        assert_eq!(line("~/Downloads/Documents", 21), "~/Downloads/Documents");
        assert_eq!(line("~/Downloads/Documents", 20), "…/Documents");
        assert_eq!(line("~/Downloads", 10), "Downloads");
        assert_eq!(line("~", 0), "…");
        let windows = r"D:\Media\Talks\2026\Keynotes";
        assert_eq!(line(windows, 22), r"D:\…\2026\Keynotes");
        assert_eq!(line(windows, 16), r"…\2026\Keynotes");
    }
}
