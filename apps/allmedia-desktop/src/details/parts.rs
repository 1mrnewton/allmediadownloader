//! The small pieces the tabs are drawn from.

use std::sync::Arc;

use gpui::{
    AnyElement, App, Div, FocusHandle, FontFeatures, ShapedLine, SharedString, TextRun, Window,
    canvas, div, prelude::*, px,
};

use crate::{
    format,
    theme::{KeyboardNav, SP_16, TEXT_FIT_SLACK, TEXT_MD, TextExt, Theme},
    ui::TooltipExt,
};

/// Names of files and downloads: as the interface, but with the figures as
/// wide as they are. (§3; this belongs to `theme.rs`.)
pub(super) fn features_name() -> FontFeatures {
    FontFeatures(Arc::new(vec![("cv05".into(), 1)]))
}

/// The one line of a tab that has nothing to show.
pub(super) fn nothing(text: &'static str, t: &Theme) -> Div {
    div()
        .flex()
        .size_full()
        .items_center()
        .justify_center()
        .px(px(SP_16))
        .text(TEXT_MD)
        .text_color(t.text_tertiary)
        .text_center()
        .child(text)
}

/// Whether the last move was made with the keyboard.
pub(super) fn is_keyboard_nav(cx: &App) -> bool {
    cx.try_global::<KeyboardNav>().is_some_and(|nav| nav.0)
}

/// Whether the ring of what has this focus is drawn.
pub(super) fn shows_ring(focus: &FocusHandle, window: &Window, cx: &App) -> bool {
    focus.is_focused(window) && window.is_window_active() && is_keyboard_nav(cx)
}

// ---- a link or a path in a small room -------------------------------------------

/// A link or a path on one line, shortened in the middle, and as far as the
/// room asks for it. What was left out is in the tooltip. It is as wide as
/// its text, or as the room.
pub(super) fn short_line(id: &'static str, whole: impl Into<SharedString>) -> Div {
    let whole = whole.into();
    let longest = SharedString::from(format::middle(&whole));
    let takes_room = div()
        .invisible()
        .overflow_hidden()
        .whitespace_nowrap()
        .child(longest);
    // The text is chosen when the room is known.
    let drawn = canvas(
        move |bounds, window, cx| {
            // Layout rounds sizes, and a text must not be cut for that.
            let room = bounds.size.width.ceil() * TEXT_FIT_SLACK;
            let fits = |line: &str| shape(line.to_owned().into(), window).width <= room;
            let shown = SharedString::from(shorten(&whole, fits));
            let tip = (shown != whole).then(|| {
                let mut tip: AnyElement = div().id(id).size_full().tip(whole).into_any_element();
                tip.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
                tip
            });
            (shape(shown, window), tip)
        },
        |bounds, (line, tip), window, cx| {
            // Failing to draw one glyph is no reason to stop.
            let _ = line.paint(bounds.origin, window.line_height(), window, cx);
            if let Some(mut tip) = tip {
                tip.paint(window, cx);
            }
        },
    );
    div()
        .relative()
        .min_w_0()
        .child(takes_room)
        .child(drawn.absolute().inset_0())
}

/// A line of text in the style in force.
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

/// What stands for the parts that are left out.
const LEFT_OUT: &str = "…";

/// The text as everywhere in the app, and where that is too long as much of
/// its end as fits, from a stroke on: the end tells one from another. Of a
/// magnet link the beginning says more.
fn shorten(whole: &str, fits: impl Fn(&str) -> bool) -> String {
    let short = format::middle(whole);
    if fits(&short) {
        return short;
    }
    let cuts = || short.char_indices().map(|(at, _)| at).skip(1);
    let beginning = || {
        let mut ends: Vec<_> = cuts().collect();
        ends.reverse();
        ends.into_iter()
            .map(|end| format!("{}{LEFT_OUT}", short[..end].trim_end()))
            .find(|line| fits(line))
            .unwrap_or_else(|| LEFT_OUT.to_owned())
    };
    if short.starts_with("magnet:") {
        return beginning();
    }
    let end_from = |at: usize| format!("{LEFT_OUT}{}", &short[at..]);
    let at_strokes = cuts().filter(|&at| {
        short[at..].starts_with(['/', '\\'])
            // The mark of the first cut does not follow that of this one.
            && !short[at + 1..].starts_with(LEFT_OUT)
    });
    let mut ends = at_strokes.map(end_from);
    ends.find(|line| fits(line))
        .or_else(|| cuts().map(end_from).find(|line| fits(line)))
        .unwrap_or_else(|| LEFT_OUT.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(whole: &str, room: usize) -> String {
        shorten(whole, |line| line.chars().count() <= room)
    }

    #[test]
    fn a_link_keeps_its_end_when_it_is_shortened() {
        let link = "https://releases.example.com/26.04/images/desktop-amd64.iso";
        assert_eq!(line(link, 99), "releases.example.com/…/desktop-amd64.iso");
        assert_eq!(line(link, 40), "releases.example.com/…/desktop-amd64.iso");
        assert_eq!(line(link, 39), "…/desktop-amd64.iso");
        assert_eq!(line(link, 19), "…/desktop-amd64.iso");
        assert_eq!(line(link, 18), "…desktop-amd64.iso");
        assert_eq!(line(link, 10), "…amd64.iso");
        assert_eq!(line(link, 1), "…");
        assert_eq!(line(link, 0), "…");
    }

    #[test]
    fn a_path_keeps_its_folder() {
        let path = "~/Movies/Conference recordings/2026/Keynotes";
        assert_eq!(line(path, 25), "~/…/2026/Keynotes");
        assert_eq!(line(path, 16), "…/2026/Keynotes");
        assert_eq!(line(path, 14), "…/Keynotes");
        assert_eq!(line(r"D:\Media\Talks\2026\Keynotes", 12), r"…\Keynotes");
    }

    #[test]
    fn a_magnet_link_keeps_its_beginning() {
        let magnet = "magnet:?xt=urn:btih:c9e15763f722f23e98a29decdfae341b98d53056";
        assert_eq!(line(magnet, 24), "magnet:?xt=urn:btih:c9e…");
    }
}
