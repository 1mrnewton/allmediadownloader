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
    // Measuring a line is what costs here, and a link may have thousands of
    // characters. A longer line is a wider one, so the place of the cut is
    // found by halves.
    let cuts: Vec<usize> = short.char_indices().map(|(at, _)| at).skip(1).collect();
    if short.starts_with("magnet:") {
        let until = |end: usize| format!("{}{LEFT_OUT}", short[..end].trim_end());
        let fitting = cuts.partition_point(|&end| fits(&until(end)));
        return cuts[..fitting]
            .last()
            .map_or_else(|| LEFT_OUT.to_owned(), |&end| until(end));
    }
    let end_from = |at: usize| format!("{LEFT_OUT}{}", &short[at..]);
    let longest_of = |cuts: &[usize]| {
        let too_long = cuts.partition_point(|&at| !fits(&end_from(at)));
        cuts.get(too_long).map(|&at| end_from(at))
    };
    let is_at_stroke = |at: usize| {
        short[at..].starts_with(['/', '\\'])
            // The mark of the first cut does not follow that of this one.
            && !short[at + 1..].starts_with(LEFT_OUT)
    };
    let strokes: Vec<usize> = cuts
        .iter()
        .copied()
        .filter(|&at| is_at_stroke(at))
        .collect();
    longest_of(&strokes)
        .or_else(|| longest_of(&cuts))
        .unwrap_or_else(|| LEFT_OUT.to_owned())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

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

    #[test]
    fn a_link_of_thousands_of_characters_is_measured_a_few_times() {
        let tracker = |i| format!("&tr=udp%3A%2F%2Ftracker{i}.example.org%3A1337%2Fannounce");
        let hash = "c9e15763f722f23e98a29decdfae341b98d53056";
        let magnet =
            format!("magnet:?xt=urn:btih:{hash}") + &(0..80).map(tracker).collect::<String>();
        // Without a folder there is no middle to leave out.
        let signed = format!(
            "https://files.example.org/file.zip?Signature={}",
            "aB3/x9~Q".repeat(500)
        );
        for link in [magnet, signed] {
            assert!(link.len() > 4000);
            for room in [0, 1, 2, 30, 200, 3000] {
                let calls = Cell::new(0);
                let shown = shorten(&link, |line| {
                    calls.set(calls.get() + 1);
                    line.chars().count() <= room
                });
                assert!(calls.get() <= 30, "{} for {room}", calls.get());
                // As much of it as there is room for, or up to a stroke.
                let length = shown.chars().count();
                let least = if link.starts_with("magnet:") {
                    room
                } else {
                    room.saturating_sub(8)
                };
                assert!(
                    (least.max(1)..=room.max(1)).contains(&length),
                    "{length} of {room}"
                );
            }
        }
    }
}
