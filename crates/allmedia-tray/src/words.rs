//! How the menu writes numbers and names. The numbers follow the same rules as
//! the window's (section 8.4 of the design system).

/// The most characters of a file's name in the menu. The system makes a menu
/// as wide as its longest item, and a name can be of any length.
const LONGEST_NAME: usize = 48;

/// Stands for what was left out of a long name.
const LEFT_OUT: char = '…';

/// Stands for a name that says nothing.
const NO_NAME: &str = "–";

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
const STEP: f64 = 1024.0;

/// A size per second: `2.86 MB/s`, `310 KB/s`. Three significant digits from
/// 1 KB up, whole numbers under it.
pub(crate) fn speed(bytes_per_sec: u64) -> String {
    let mut value = bytes_per_sec as f64;
    let mut unit = 0;
    // What would round up to 1024 moves on, so "1024 KB/s" is never written.
    while unit < UNITS.len() - 1 && value.round() >= STEP {
        value /= STEP;
        unit += 1;
    }
    // The limits are where rounding to the shorter form carries over: 9.996
    // is "10.0", not "10.00".
    let digits = if unit == 0 || value >= 99.95 {
        0
    } else if value >= 9.995 {
        1
    } else {
        2
    };
    format!("{value:.digits$} {}/s", UNITS[unit])
}

/// A whole number with a comma between thousands: `1,204`.
pub(crate) fn count(n: usize) -> String {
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

/// A file's name, fit for one line of a menu. Names come from servers: they
/// can hold characters that break the line, turn the direction of the text or
/// cannot be seen, and none of those is kept. A long name loses its middle,
/// because the ending says what kind of file it is.
pub(crate) fn name(raw: &str) -> String {
    let shown: String = raw
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !is_hidden(*c))
        .collect();
    let shown = shown.split(' ').filter(|word| !word.is_empty());
    let shown = shown.collect::<Vec<_>>().join(" ");
    if shown.chars().all(is_blank) {
        return NO_NAME.to_owned();
    }
    middle(&shown)
}

fn middle(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= LONGEST_NAME {
        return name.to_owned();
    }
    let kept = LONGEST_NAME - 1;
    let head: String = chars[..kept.div_ceil(2)].iter().collect();
    let tail: String = chars[chars.len() - kept / 2..].iter().collect();
    format!("{}{LEFT_OUT}{}", head.trim_end(), tail.trim_start())
}

/// Characters that turn the direction of the text, take no room, or are
/// switches and notes that nobody sees. The joiners and the variation
/// selectors are not among them: emoji and several scripts are written with
/// those.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        // Direction: marks, embeddings, overrides and isolates.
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
/// nothing.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_have_three_digits_and_a_unit() {
        for (bytes, written) in [
            (0, "0 B/s"),
            (512, "512 B/s"),
            (1024, "1.00 KB/s"),
            (317_440, "310 KB/s"),
            (1_048_064, "1.00 MB/s"),
            (2_998_927, "2.86 MB/s"),
            (5_641_339, "5.38 MB/s"),
            (10_481_000, "10.0 MB/s"),
            (24_956_108, "23.8 MB/s"),
            (1_524_713_390, "1.42 GB/s"),
        ] {
            assert_eq!(speed(bytes), written);
        }
    }

    #[test]
    fn counts_have_a_comma_between_thousands() {
        for (n, written) in [
            (0, "0"),
            (999, "999"),
            (1204, "1,204"),
            (1_234_567, "1,234,567"),
        ] {
            assert_eq!(count(n), written);
        }
    }

    #[test]
    fn a_name_keeps_nothing_that_hides_or_breaks() {
        for (raw, shown) in [
            ("Holiday.mp4", "Holiday.mp4"),
            // Reads as "photoexe.jpg" with the override in it.
            ("photo\u{202E}gpj.exe", "photogpj.exe"),
            ("\u{2067}a\u{2069}\u{200B}b\u{FEFF}", "ab"),
            ("one\r\ntwo\tthree\u{7}\u{1b}[31m", "one two three[31m"),
            ("a\u{2028}b\u{2029}c\u{85}d", "a b c d"),
            ("  a   b  ", "a b"),
            ("", "–"),
            (" \u{202E}\n", "–"),
            ("\u{3164}\u{200D}", "–"),
            // Scripts and emoji that need their joiners keep them.
            ("👩\u{200D}🚀.png", "👩\u{200D}🚀.png"),
        ] {
            assert_eq!(name(raw), shown, "{raw:?}");
        }
    }

    #[test]
    fn a_long_name_loses_its_middle() {
        let whole = "x".repeat(LONGEST_NAME);
        assert_eq!(name(&whole), whole);

        let long = format!("{}{}.mp4", "a".repeat(5000), "z".repeat(5000));
        let shown = name(&long);
        assert_eq!(shown.chars().count(), LONGEST_NAME);
        assert_eq!(shown, format!("{}…{}.mp4", "a".repeat(24), "z".repeat(19)));

        // Many bytes in each character, and spaces where the cut falls.
        let wide = format!("{} {}", "é".repeat(23), "語".repeat(60));
        assert_eq!(
            name(&wide),
            format!("{}…{}", "é".repeat(23), "語".repeat(23))
        );
    }
}
