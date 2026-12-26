//! What a notification says is one short line of plain text, whatever a
//! server made of a name.

/// Of a title, in characters. A banner shows less on every system and cuts the
/// rest itself; this keeps a name of thousands of characters away from it.
pub(crate) const MAX_TITLE: usize = 80;
/// Of a body, in characters. The app's own sentences have at most 100.
pub(crate) const MAX_BODY: usize = 200;
/// The end of a name that stays when it is cut, enough for its extension.
const TAIL: usize = 16;

/// `text` on one line, without the characters that show nothing and change what
/// is around them: control characters, marks that turn the direction of the text
/// (`exe.jpg` may be `gpj.exe`), signs that nobody sees. Runs of blanks become
/// one space, so an extension can't be pushed out of sight. What has nothing to
/// show comes out empty.
///
/// The sets of characters below are those the desktop app cleans the names in a
/// torrent with (`apps/allmedia-desktop/src/torrents/names.rs`).
pub(crate) fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = false;
    for c in text.chars() {
        if is_blank(c) {
            blank = true;
            continue;
        }
        // A joiner after a blank has nothing to join, and would keep that blank
        // apart from the next one.
        let alone = joins(c) && (blank || out.is_empty());
        if c.is_control() || is_hidden(c) || alone {
            continue;
        }
        if blank && !out.is_empty() {
            out.push(' ');
        }
        blank = false;
        out.push(c);
    }
    out
}

/// A test here and one in `apps/allmedia-desktop/src/torrents/names.rs` hold the
/// list, so that both leave out the same ones.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        // Marks, embeddings, overrides and isolates of the text's direction.
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            // Places to break a word or not to, and signs that are not written.
            | '\u{ad}' | '\u{34f}' | '\u{180e}' | '\u{200b}' | '\u{2060}'..='\u{2064}' | '\u{feff}'
            // Old switches for the shape of digits and letters, and notes between
            // the lines.
            | '\u{206a}'..='\u{206f}' | '\u{fff9}'..='\u{fffb}'
            // Tags: a second alphabet that nobody sees.
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// White space, and letters without ink: the Korean fillers, and Braille without
/// a dot.
fn is_blank(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}' | '\u{2800}'
        )
}

/// Joiners and variation selectors, which work on the character before them.
/// Emoji and several scripts are written with these.
fn joins(c: char) -> bool {
    matches!(
        c,
        '\u{200c}' | '\u{200d}' | '\u{180b}'..='\u{180d}' | '\u{180f}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}'
    )
}

/// A name of at most `max` characters: its beginning, `…`, and its end with the
/// extension.
pub(crate) fn cut_middle(name: &str, max: usize) -> String {
    let length = name.chars().count();
    if length <= max {
        return name.to_owned();
    }
    let head = name.chars().take(max.saturating_sub(TAIL + 1));
    let tail = name.chars().skip(length - TAIL.min(max));
    head.chain(['…']).chain(tail).collect()
}

/// A sentence of at most `max` characters, cut at its end.
pub(crate) fn cut_end(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head = text.chars().take(max.saturating_sub(1));
    head.chain(['…']).collect()
}

/// `text` for a reader of markup, who then shows it as it is.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A size in units of 1024: whole numbers under 1 KB, three significant digits
/// from there up. `512 B`, `1.50 KB`, `700 MB`, `1.42 GB`.
pub(crate) fn size(bytes: u64) -> String {
    const LARGER: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // What would be written as 1024 belongs to the next unit.
    while unit < LARGER.len() - 1 && value.round() >= 1024.0 {
        value /= 1024.0;
        unit += 1;
    }
    // Where rounding carries over to one more digit before the point.
    let decimals = match value {
        v if v < 9.995 => 2,
        v if v < 99.95 => 1,
        _ => 0,
    };
    format!("{value:.decimals$} {}", LARGER[unit])
}

/// `1 download`, `1,204 downloads`.
pub(crate) fn downloads(n: u64) -> String {
    let what = if n == 1 { "download" } else { "downloads" };
    format!("{} {what}", count(n))
}

/// A whole number with a comma between thousands.
pub(crate) fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::ops::RangeInclusive;

    use super::*;

    /// The same list is in the tests of
    /// `apps/allmedia-desktop/src/torrents/names.rs`. A character that goes in
    /// or out of one goes in or out of the other.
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
    fn no_other_characters_are_hidden_than_in_the_name_of_a_torrent() {
        for c in '\0'..=char::MAX {
            let listed = HIDDEN.iter().any(|range| range.contains(&c));
            assert_eq!(is_hidden(c), listed, "U+{:04X}", u32::from(c));
        }
    }

    #[test]
    fn what_shows_nothing_goes_and_blanks_become_one_space() {
        let cases = [
            ("a.zip", "a.zip"),
            ("exe.\u{202e}gpj.exe", "exe.gpj.exe"),
            ("\u{200f}a\u{200e}b\u{61c}c\u{2066}d\u{2069}", "abcd"),
            ("a\u{0}b\u{7}c\u{1b}[31md\u{9b}e", "abc[31mde"),
            (
                "one\r\n two\tthree\u{2028}four\u{85}five",
                "one two three four five",
            ),
            (
                "film.mp4                              .exe",
                "film.mp4 .exe",
            ),
            ("film\u{a0}\u{3000}one", "film one"),
            ("  a  ", "a"),
            ("a \u{202e} b", "a b"),
            ("a\u{200b}b\u{2060}c\u{feff}", "abc"),
            ("a\u{ad}b\u{206a}c\u{2063}d\u{180e}e.zip", "abcde.zip"),
            ("a\u{34f}b\u{fff9}c\u{e0041}\u{e007f}d", "abcd"),
            // A family and a Persian word, both written with a joiner.
            (
                "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f466}",
                "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f466}",
            ),
            (
                "\u{645}\u{6cc}\u{200c}\u{62e}",
                "\u{645}\u{6cc}\u{200c}\u{62e}",
            ),
            // A sign that has a second form, chosen by the selector.
            ("\u{2764}\u{fe0f}.png", "\u{2764}\u{fe0f}.png"),
            ("\u{202e}\n\u{0}", ""),
            ("", ""),
        ];
        for (dirty, expected) in cases {
            assert_eq!(clean(dirty), expected, "{dirty:?}");
        }
    }

    #[test]
    fn no_gap_pushes_an_extension_out_of_sight() {
        let gaps = [
            " ",
            "\u{2800}",
            "\u{3164}",
            "\u{115f}\u{1160}\u{ffa0}",
            "\u{3000}\u{ad}",
            // The joiners don't keep the blanks apart.
            " \u{200d}",
            "\u{2800}\u{fe0f}\u{200c}",
        ];
        for gap in gaps {
            let name = format!("film.mp4{}.exe", gap.repeat(30));
            assert_eq!(clean(&name), "film.mp4 .exe", "{gap:?}");
        }
    }

    #[test]
    fn what_has_nothing_to_show_is_empty() {
        let nothing = [
            "\u{3164}",
            "\u{2800} \u{2800}",
            "\u{115f}\u{1160}\u{ffa0}",
            "\u{ad}",
            "\u{200d}",
            "\u{200c}\u{fe0f}\u{180b}\u{e0100}",
            "\u{e0041}\u{e0042}",
            " \u{200d} ",
        ];
        for text in nothing {
            assert_eq!(clean(text), "", "{text:?}");
        }
    }

    #[test]
    fn a_long_name_keeps_its_beginning_and_its_extension() {
        let name = format!("{}.part1.rar", "x".repeat(300));
        let cut = cut_middle(&name, MAX_TITLE);
        assert_eq!(cut.chars().count(), MAX_TITLE);
        assert!(cut.starts_with("xxxx"), "{cut}");
        assert!(cut.ends_with("…xxxxxx.part1.rar"), "{cut}");

        let fits = "y".repeat(MAX_TITLE);
        assert_eq!(cut_middle(&fits, MAX_TITLE), fits);
        // Characters are counted, not bytes, and none is cut in two.
        let wide = "é".repeat(MAX_TITLE + 1);
        assert_eq!(cut_middle(&wide, MAX_TITLE).chars().count(), MAX_TITLE);
    }

    #[test]
    fn a_long_sentence_is_cut_at_its_end() {
        assert_eq!(cut_end("No peers were found.", 20), "No peers were found.");
        assert_eq!(cut_end("No peers were found.", 9), "No peers…");
    }

    #[test]
    fn markup_is_escaped() {
        assert_eq!(
            escape("Failed · <a href=\"x\">R&D</a> &amp;"),
            "Failed · &lt;a href=\"x\"&gt;R&amp;D&lt;/a&gt; &amp;amp;"
        );
    }

    #[test]
    fn sizes_as_in_the_window() {
        let cases = [
            (0, "0 B"),
            (512, "512 B"),
            (1023, "1023 B"),
            (1536, "1.50 KB"),
            (10_235, "10.0 KB"),
            (24_956_109, "23.8 MB"),
            (734_003_200, "700 MB"),
            (1_048_575, "1.00 MB"),
            (1_524_713_390, "1.42 GB"),
            (u64::MAX, "16777216 TB"),
        ];
        for (bytes, expected) in cases {
            assert_eq!(size(bytes), expected);
        }
    }

    #[test]
    fn one_and_many() {
        assert_eq!(downloads(1), "1 download");
        assert_eq!(downloads(5), "5 downloads");
        assert_eq!(downloads(1204), "1,204 downloads");
        assert_eq!(downloads(1_000_000), "1,000,000 downloads");
    }
}
