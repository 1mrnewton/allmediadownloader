//! The small pieces the tabs are drawn from.

use gpui::{Div, SharedString, div, prelude::*, px};

use crate::{
    format,
    theme::{SP_16, TEXT_MD, TextExt, Theme},
    ui::{Fitted, fitted_line},
};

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

// ---- a link in a small room -----------------------------------------------------

/// A link on one line, shortened in the middle, and as far as the room asks
/// for it. What was left out is in the tooltip.
///
/// A query and a fragment are never drawn: in a signed link they are longer
/// than all the rest, and say nothing of what it leads to. In a magnet link
/// there is nothing else.
pub(super) fn link_line(id: &'static str, link: SharedString) -> Fitted {
    let short: SharedString = short_link(&link).into();
    fitted_line(id, link, short.clone(), move |fits| shorten(&short, fits))
}

fn short_link(link: &str) -> String {
    if link.starts_with("magnet:") {
        return link.to_owned();
    }
    let end = link.find(['?', '#']).unwrap_or(link.len());
    format::middle(&link[..end])
}

/// What stands for the parts that are left out.
const LEFT_OUT: &str = "…";

/// A link that is short already, and where that is too long as much of its
/// end as fits, from a stroke on: the end tells one from another. Of a magnet
/// link the beginning says more.
fn shorten(short: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(short) {
        return short.to_owned();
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
        short[at..].starts_with('/')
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

    fn line(link: &str, room: usize) -> String {
        shorten(&short_link(link), |line| line.chars().count() <= room)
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
    fn a_signed_link_says_where_it_leads_and_nothing_of_its_signature() {
        let signed = "https://files.example.org/image.iso?Signature=aB3/x9~Q&Expires=1#t=2";
        assert_eq!(line(signed, 99), "files.example.org/image.iso");
        assert_eq!(line(signed, 26), "…/image.iso");
        assert_eq!(line(signed, 11), "…/image.iso");
        assert_eq!(line(signed, 6), "…e.iso");
        assert_eq!(line("https://example.org?key=1", 99), "example.org");
        assert_eq!(line("https://example.org/#part/2", 99), "example.org/");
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
        let long = format!("https://files.example.org/{}", "aB3-x9~Q".repeat(500));
        for link in [magnet, long] {
            assert!(link.len() > 4000);
            for room in [0, 1, 2, 30, 200, 3000] {
                let calls = Cell::new(0);
                let shown = shorten(&short_link(&link), |line| {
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
