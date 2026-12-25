//! A line of text that says as much as there is room for. How much that is
//! is known only when the line has been laid out, so the words are chosen
//! then. What was left out is in the tooltip.

use std::path::Path;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, ShapedLine, SharedString, Style, TextRun,
    Window, div, prelude::*, px, size,
};

use super::categories::{Category, matches_line};
use crate::{format, paths, theme::TEXT_FIT_SLACK, ui::TooltipExt};

/// Says whether a line fits.
type Fits<'a> = &'a dyn Fn(&str) -> bool;

pub(super) struct Fitted {
    id: &'static str,
    /// For the tooltip.
    whole: SharedString,
    /// What it says with all the room it can use.
    longest: SharedString,
    best: Box<dyn Fn(Fits) -> String>,
    line: Option<ShapedLine>,
    tip: Option<AnyElement>,
}

/// A path, shortened in the middle.
pub(super) fn path_line(id: &'static str, path: &Path) -> Fitted {
    let whole = paths::shown(path);
    Fitted {
        id,
        longest: format::middle(&whole).into(),
        whole: whole.clone().into(),
        best: Box::new(move |fits| short_path(&whole, fits)),
        line: None,
        tip: None,
    }
}

/// What a category matches, and how much more.
pub(super) fn rules_line(id: &'static str, category: &Category) -> Fitted {
    let rules: Vec<_> = category.rules().map(str::to_owned).collect();
    let whole = SharedString::from(rules.join(" "));
    Fitted {
        id,
        longest: whole.clone(),
        whole,
        best: Box::new(move |fits| matches_line(rules.iter().map(String::as_str), fits)),
        line: None,
        tip: None,
    }
}

/// A path as everywhere in the app, and where that is too long only its last
/// two parts, or its last. The end of a path says the most.
fn short_path(whole: &str, fits: impl Fn(&str) -> bool) -> String {
    let short = format::middle(whole);
    if fits(&short) {
        return short;
    }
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
    let name = parts.last().copied().unwrap_or(whole);
    let shorter = [last(2), last(1), Some(name.to_owned())];
    if let Some(line) = shorter.into_iter().flatten().find(|line| fits(line)) {
        return line;
    }
    // One long name: its beginning.
    let ends = name.char_indices().map(|(at, _)| at).rev();
    ends.map(|end| format!("{}…", name[..end].trim_end()))
        .find(|line| fits(line))
        .unwrap_or_else(|| "…".to_owned())
}

/// A line of text in the style that holds where this is called: only while
/// elements are laid out or painted.
fn shape(text: SharedString, window: &Window) -> ShapedLine {
    let style = window.text_style();
    let run = TextRun {
        len: text.len(),
        font: style.font(),
        color: style.color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let size = style.font_size.to_pixels(window.rem_size());
    window.text_system().shape_line(text, size, &[run], None)
}

/// How wide a line of text is, in the same style.
pub(super) fn text_width(text: &SharedString, window: &Window) -> Pixels {
    shape(text.clone(), window).width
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
            text_width(&self.longest, window).ceil(),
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
            (self.best)(&|line| text_width(&line.to_owned().into(), window) <= room).into();
        if text != self.whole {
            let mut tip = div()
                .id(self.id)
                .size_full()
                .tip(self.whole.clone())
                .into_any_element();
            tip.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
            self.tip = Some(tip);
        }
        self.line = Some(shape(text, window));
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
