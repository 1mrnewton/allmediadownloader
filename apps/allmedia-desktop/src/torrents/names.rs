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
const NO_NAME: &str = "–";

/// Stands for what was left out of a long name.
const LEFT_OUT: char = '…';

/// A name as it is shown, on one line. Control characters become visible.
/// Characters that turn the direction of the text are left out, so that
/// `photo\u{202E}gpj.exe` reads as the program it is.
pub(super) fn shown(name: &str) -> SharedString {
    let mut chars: Vec<char> = name
        .chars()
        .filter(|c| !is_hidden(*c))
        .map(|c| if breaks_the_line(c) { VISIBLE } else { c })
        .collect();
    if chars.iter().all(|c| c.is_whitespace()) {
        return NO_NAME.into();
    }
    if chars.len() > MOST {
        let half = MOST / 2;
        chars.splice(half..chars.len() - half, [LEFT_OUT]);
    }
    chars.into_iter().collect::<String>().into()
}

fn breaks_the_line(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Marks, embeddings, overrides and isolates of the text's direction, and the
/// characters without a width. The joiners next to them in Unicode are not
/// among them: emoji and several scripts are written with those.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            | '\u{200B}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'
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
    use super::*;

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
    fn a_name_that_says_nothing_has_a_sign() {
        for name in ["", "  \u{3000}", "\u{200B}\u{202E}", "\u{FEFF} "] {
            assert_eq!(shown(name), "–");
        }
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
