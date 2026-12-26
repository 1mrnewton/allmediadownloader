//! Names out of a torrent, made fit to be shown. They come from strangers:
//! they can be of any length and hold characters that hide something. Nothing
//! here is a path to open or to write to.

use gpui::SharedString;

/// The most characters of a name that are shown anywhere. A tooltip has room
/// for fewer. It bounds the work of drawing a name, whatever its length.
const MOST: usize = 300;

/// Stands for a character that would break the line or do nothing one can see.
const VISIBLE: char = '\u{FFFD}';

/// Stands for a name that says nothing (section 8.4 of the design system).
const NO_NAME: char = '–';

/// Stands for what was left out of a long name.
const LEFT_OUT: char = '…';

/// A name as it is shown, on one line. One that is far too long loses its
/// middle.
pub(super) fn shown(name: &str) -> SharedString {
    let mut chars = visible(name);
    if chars.len() > MOST {
        let half = MOST / 2;
        chars.splice(half..chars.len() - half, [LEFT_OUT]);
    }
    chars.into_iter().collect::<String>().into()
}

/// A name for a place that cuts a long text at its end. One that is far too
/// long loses its end here too, so that it is never cut in two places.
pub(super) fn title(name: &str) -> SharedString {
    let mut chars = visible(name);
    if chars.len() > MOST {
        chars.truncate(MOST);
        chars.push(LEFT_OUT);
    }
    chars.into_iter().collect::<String>().into()
}

/// The characters of a name that can be shown, or a sign for no name. Control
/// characters become visible. Characters that turn the direction of the text
/// are left out, so that `photo\u{202E}gpj.exe` reads as the program it is.
fn visible(name: &str) -> Vec<char> {
    let chars: Vec<char> = name
        .chars()
        .filter(|c| !is_hidden(*c))
        .map(|c| if breaks_the_line(c) { VISIBLE } else { c })
        .collect();
    if chars.iter().all(|c| is_blank(*c)) {
        return vec![NO_NAME];
    }
    chars
}

fn breaks_the_line(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Marks, embeddings, overrides and isolates of the text's direction, and the
/// characters that take no room and show nothing. The joiners and the variation
/// selectors are not among them: emoji and several scripts are written with
/// those.
///
/// The notifications leave out the same ones: a test here and one in
/// `crates/allmedia-notify/src/text.rs` hold the list.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        // Direction.
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            // Places to break a word or not to, and signs that are not written.
            | '\u{00AD}' | '\u{034F}' | '\u{180E}' | '\u{200B}' | '\u{2060}'..='\u{2064}'
            | '\u{FEFF}'
            // Old switches for the shape of digits and letters, and notes
            // between the lines.
            | '\u{206A}'..='\u{206F}' | '\u{FFF9}'..='\u{FFFB}'
            // Tags: a second alphabet that nobody sees.
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// A character that leaves its place empty. A name of nothing else says
/// nothing; between others these are part of it.
fn is_blank(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            // Letters without ink: the Korean fillers, and Braille without a dot.
            '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}' | '\u{2800}'
                // Joiners and variation selectors with nothing to work on.
                | '\u{200C}' | '\u{200D}' | '\u{180B}'..='\u{180D}' | '\u{180F}'
                | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}'
        )
}

/// The whole name when it `fits`, else as much of its beginning and its
/// ending as does. The ending tells one part from the next, and what kind of
/// file it is.
pub(super) fn middle(name: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(name) {
        return name.to_owned();
    }
    let starts: Vec<usize> = name.char_indices().map(|(at, _)| at).collect();
    let with = |kept: usize| {
        let (head, tail) = (kept - kept / 2, kept / 2);
        let end = starts.get(starts.len() - tail).copied();
        let (head, tail) = (&name[..starts[head]], &name[end.unwrap_or(name.len())..]);
        format!("{}{LEFT_OUT}{}", head.trim_end(), tail.trim_start())
    };
    // The most characters that fit, between those that do and those that don't.
    let (mut fitting, mut too_many) = (0, starts.len());
    while fitting + 1 < too_many {
        let half = fitting.midpoint(too_many);
        if fits(&with(half)) {
            fitting = half;
        } else {
            too_many = half;
        }
    }
    if starts.is_empty() {
        return String::new();
    }
    with(fitting)
}

#[cfg(test)]
mod tests {
    use std::ops::RangeInclusive;

    use super::*;

    /// The same list is in the tests of `crates/allmedia-notify/src/text.rs`. A
    /// character that goes in or out of one goes in or out of the other.
    const HIDDEN: [RangeInclusive<char>; 12] = [
        '\u{AD}'..='\u{AD}',
        '\u{34F}'..='\u{34F}',
        '\u{61C}'..='\u{61C}',
        '\u{180E}'..='\u{180E}',
        '\u{200B}'..='\u{200B}',
        '\u{200E}'..='\u{200F}',
        '\u{202A}'..='\u{202E}',
        '\u{2060}'..='\u{2064}',
        '\u{2066}'..='\u{206F}',
        '\u{FEFF}'..='\u{FEFF}',
        '\u{FFF9}'..='\u{FFFB}',
        '\u{E0000}'..='\u{E007F}',
    ];

    #[test]
    fn no_other_characters_are_hidden_than_in_a_notification() {
        for c in '\0'..=char::MAX {
            let listed = HIDDEN.iter().any(|range| range.contains(&c));
            assert_eq!(is_hidden(c), listed, "U+{:04X}", u32::from(c));
        }
    }

    #[test]
    fn an_ordinary_name_stays_as_it_is() {
        for name in [
            "ubuntu-26.04-desktop-amd64.iso",
            "Kwame Nkrumah, a history (2026).mkv",
            "أغنية جديدة.mp3",
            "👩‍👩‍👧 family.jpg",
            "می‌خواهم.txt",
        ] {
            assert_eq!(shown(name), name);
        }
    }

    #[test]
    fn a_name_cannot_turn_the_text_around() {
        assert_eq!(shown("photo\u{202E}gpj.exe"), "photogpj.exe");
        assert_eq!(shown("\u{2067}a\u{2069}\u{200F}b\u{061C}"), "ab");
    }

    #[test]
    fn control_characters_are_seen() {
        assert_eq!(shown("a\nb\tc\0d\u{85}e\u{2028}f"), "a�b�c�d�e�f");
        assert_eq!(shown("\u{1b}[31mred"), "�[31mred");
    }

    #[test]
    fn characters_that_show_nothing_are_left_out() {
        let hidden = "\u{00AD}\u{034F}\u{180E}\u{200B}\u{2060}\u{2064}\u{206A}\u{206B}\u{206F}\
                      \u{FEFF}\u{FFF9}\u{FFFB}\u{E0001}\u{E0020}\u{E0041}\u{E007F}";
        for c in hidden.chars() {
            let name = format!("in{c}voice.pdf");
            assert_eq!(shown(&name), "invoice.pdf", "U+{:04X}", u32::from(c));
        }
    }

    #[test]
    fn a_name_that_says_nothing_has_a_sign() {
        for name in [
            "",
            "  \u{3000}",
            "\u{200B}\u{202E}",
            "\u{FEFF} ",
            "\u{E0041}\u{E0042}",
            // Letters without ink.
            "\u{3164}",
            "\u{FFA0}\u{FFA0}",
            "\u{115F}\u{1160}",
            "\u{2800} \u{2800}",
            // Joiners with nothing to join.
            "\u{200D}\u{FE0F}",
        ] {
            assert_eq!(shown(name), "–", "{name:?}");
        }
        // Beside others they are part of the name.
        assert_eq!(shown("⠓\u{2800}⠊"), "⠓\u{2800}⠊");
    }

    #[test]
    fn a_very_long_name_keeps_both_ends() {
        let name = format!("begin{}end.mkv", "é".repeat(1_000_000));
        let shown = shown(&name);
        assert_eq!(shown.chars().count(), MOST + 1);
        assert!(shown.starts_with("begin") && shown.ends_with("end.mkv"));
        assert!(shown.contains('…'));
    }

    #[test]
    fn a_very_long_title_is_cut_once_at_its_end() {
        let name = format!("begin\n{}end.mkv", "é".repeat(1_000_000));
        let cut = title(&name);
        assert_eq!(cut.chars().count(), MOST + 1);
        assert!(cut.starts_with("begin\u{FFFD}é"));
        assert_eq!(cut.find('…'), Some(cut.len() - '…'.len_utf8()));
        // One that is not that long is left to the place that shows it.
        let name = "é".repeat(MOST);
        assert_eq!(title(&name), name);
        assert_eq!(title("\u{202E} "), "–");
    }

    #[test]
    fn a_name_is_cut_in_the_middle() {
        let line = |name: &str, room: usize| middle(name, |line| line.chars().count() <= room);
        let name = "holiday in Kumasi, part 12.mkv";
        assert_eq!(line(name, 30), name);
        assert_eq!(line(name, 29), "holiday in Kum…i, part 12.mkv");
        // No space is left beside the sign.
        assert_eq!(line(name, 22), "holiday in…part 12.mkv");
        assert_eq!(line(name, 9), "holi….mkv");
        assert_eq!(line(name, 2), "h…");
        assert_eq!(line(name, 1), "…");
        assert_eq!(line(name, 0), "…");
        // Never inside a character.
        assert_eq!(line("ééééé", 4), "éé…é");
        assert_eq!(line("é", 0), "…");
        assert_eq!(line("", 0), "");
    }
}
