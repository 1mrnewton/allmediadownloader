//! Character references: `&amp;`, `&hellip;`, `&#39;`, `&#x2F;`.

use std::{borrow::Cow, cmp::Ordering};

/// All names of the HTML standard that end in a semicolon, sorted: a line has
/// the name, the one or two characters it stands for, and a `*` if browsers
/// read it without the semicolon too. The standard says that its list never
/// changes: <https://html.spec.whatwg.org/multipage/named-characters.html>.
///
/// All of them, for they are 27 KB as text. Those of HTML 4 alone would be
/// 3 KB, and titles would still have an `&apos;` or a `&lsqb;` in them.
const NAMES: &str = include_str!("entities.txt");

/// The longest one, `CounterClockwiseContourIntegral`.
const LONGEST_NAME: usize = 31;

/// Decodes HTML character references. What is not one stays as it is.
///
/// A name without a semicolon counts if browsers read it that way, and no `=`,
/// letter or digit follows. That is their rule for attributes, where a link
/// can have a parameter called `copy`. In text they are less strict: `&copy=`
/// is a sign there, and `&notes` has one. It is the same here for both, as
/// links are found in texts and scripts too.
pub fn unescape(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        let read = match rest.strip_prefix('#') {
            Some(number) => numbered(number, &mut out),
            None => named(rest, &mut out),
        };
        match read {
            Some(after) => rest = after,
            None => out.push('&'),
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Writes the character with the number that `text` starts with, and returns
/// what comes after it. The semicolon may be missing.
fn numbered<'a>(text: &'a str, out: &mut String) -> Option<&'a str> {
    let (digits, radix) = match text.strip_prefix(['x', 'X']) {
        Some(digits) => (digits, 16),
        None => (text, 10),
    };
    let end = digits.find(|c: char| !c.is_digit(radix));
    let (digits, after) = digits.split_at(end.unwrap_or(digits.len()));
    if digits.is_empty() {
        return None;
    }
    // Too large a number is no character, like those that `char` refuses.
    let number = u32::from_str_radix(digits, radix).unwrap_or(u32::MAX);
    out.push(match number {
        0x80..=0x9f => of_windows(number),
        0 => char::REPLACEMENT_CHARACTER,
        _ => char::from_u32(number).unwrap_or(char::REPLACEMENT_CHARACTER),
    });
    Some(after.strip_prefix(';').unwrap_or(after))
}

/// What browsers show for the numbers of the control characters from 128 to
/// 159: pages that have them mean the characters of Windows-1252. Five stand
/// for none there and stay what they are.
fn of_windows(number: u32) -> char {
    const SHOWN: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    SHOWN[(number - 0x80) as usize]
}

/// Writes what the name at the start of `text` stands for, and returns what
/// comes after it.
fn named<'a>(text: &'a str, out: &mut String) -> Option<&'a str> {
    // One byte more than a name can have, to see where it ends.
    let start = text.as_bytes().iter().take(LONGEST_NAME + 1);
    let len = start.take_while(|b| b.is_ascii_alphanumeric()).count();
    if len == 0 {
        return None;
    }
    let (name, after) = text.split_at(len);
    let characters = look_up(name)?;
    let after = match after.strip_prefix(';') {
        Some(after) => after,
        None if characters.ends_with('*') && !after.starts_with('=') => after,
        None => return None,
    };
    let codes = characters.split(' ');
    out.extend(codes.filter_map(|code| char::from_u32(u32::from_str_radix(code, 16).ok()?)));
    Some(after)
}

/// The rest of the line in [`NAMES`] that starts with `name`.
fn look_up(name: &str) -> Option<&'static str> {
    // Both are always where a line starts.
    let (mut low, mut high) = (0, NAMES.len());
    while low < high {
        let middle = low + (high - low) / 2;
        let start = NAMES[..middle].rfind('\n').map_or(0, |end| end + 1);
        let (line, _) = NAMES[start..].split_once('\n')?;
        let (found, characters) = line.split_once(' ')?;
        match found.cmp(name) {
            Ordering::Less => low = start + line.len() + 1,
            Ordering::Equal => return Some(characters),
            Ordering::Greater => high = start,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name, the characters and the mark of every line.
    fn names() -> impl Iterator<Item = (&'static str, String, bool)> {
        NAMES.lines().map(|line| {
            let mut words: Vec<&str> = line.split(' ').collect();
            let stands_alone = words.last() == Some(&"*");
            if stands_alone {
                words.pop();
            }
            let character = |code: &&str| {
                let code = u32::from_str_radix(code, 16).expect("a number");
                char::from_u32(code).expect("a character")
            };
            let characters = words[1..].iter().map(character).collect();
            (words[0], characters, stands_alone)
        })
    }

    #[test]
    fn the_table_is_sorted_and_whole() {
        let all: Vec<_> = names().collect();
        assert!(all.is_sorted_by(|a, b| a.0 < b.0));
        assert!(NAMES.ends_with('\n'));
        assert_eq!(all.len(), 2125);
        assert_eq!(all.iter().filter(|(.., alone)| *alone).count(), 106);
        assert_eq!(all.iter().map(|(name, ..)| name.len()).max(), Some(31));
        for (name, characters, stands_alone) in all {
            assert!(name.bytes().all(|b| b.is_ascii_alphanumeric()), "{name}");
            assert!((1..=2).contains(&characters.chars().count()), "{name}");
            assert_eq!(unescape(&format!("&{name};")), characters);
            let bare = format!("&{name}");
            let want = if stands_alone { &characters } else { &bare };
            assert_eq!(unescape(&bare), *want);
        }
    }

    #[test]
    fn names_that_pages_have() {
        for (text, want) in [
            (
                "M&uuml;nchen &ndash; it&rsquo;s here&hellip;",
                "München – it’s here…",
            ),
            ("a &lt;b&gt; &quot;c&quot; &apos;", "a <b> \"c\" '"),
            ("1&nbsp;km &euro; &trade;&NewLine;", "1\u{a0}km € ™\n"),
            // Two characters.
            ("&fjlig;ord &ngE;", "fjord ≧\u{338}"),
            ("&CounterClockwiseContourIntegral;", "∳"),
            // Upper and lower case are two names, or one of them is none.
            ("&Uuml;&uuml; &AMP;&Amp;", "Üü &&Amp;"),
            // One round: what comes out is not read again.
            ("&amp;lt; &amp;amp;", "&lt; &amp;"),
            ("&notin;", "∉"),
        ] {
            assert_eq!(unescape(text), want);
        }
        assert!(matches!(unescape("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn what_is_no_name_stays() {
        for text in [
            "AT&T &unknown; & ; &; &",
            "&notanentity; &hellipx; &hellip",
            "&CounterClockwiseContourIntegrals;",
            "?a=1&copy=2&lt5&regx",
            "&é; &e\u{301};",
        ] {
            assert_eq!(unescape(text), text);
        }
    }

    #[test]
    fn names_without_a_semicolon() {
        assert_eq!(unescape("&copy 2024, AT&amp T &lt"), "© 2024, AT& T <");
        assert_eq!(
            unescape("&copy2024 &copy= &not-in"),
            "&copy2024 &copy= ¬-in"
        );
    }

    #[test]
    fn numbers() {
        for (text, want) in [
            ("&#39;c&#x27; &#47; &#X2f;", "'c' / /"),
            // As browsers show them: characters of Windows-1252.
            ("&#150; &#x97; &#128;&#159;", "– — €Ÿ"),
            ("&#129;&#160;", "\u{81}\u{a0}"),
            // None at all, half of one, and past the last one.
            ("&#0;&#xD800;&#x110000;", "\u{fffd}\u{fffd}\u{fffd}"),
            ("&#99999999999999999999;", "\u{fffd}"),
            // The semicolon may be missing.
            ("&#39s &#x1F305 &#38;#39;", "'s 🌅 &#39;"),
            ("&#; &#x; &#xg; &#-1; &# &#", "&#; &#x; &#xg; &#-1; &# &#"),
        ] {
            assert_eq!(unescape(text), want);
        }
    }

    #[test]
    fn ampersand_near_multibyte_text() {
        assert_eq!(unescape("Rock & roll 🌅"), "Rock & roll 🌅");
        // The character starts at every distance from the '&', so it also
        // straddles the end of what is looked at.
        for offset in 1..=LONGEST_NAME + 4 {
            for c in ["é", "€", "🌅"] {
                let s = format!("&{}{c}; tail", "x".repeat(offset - 1));
                assert_eq!(unescape(&s), s, "offset {offset}");
            }
        }
        assert_eq!(unescape("é&amp;🌅&#x1F305;"), "é&🌅🌅");
    }

    #[test]
    fn unescape_never_panics() {
        const PARTS: [&str; 16] = [
            "&",
            ";",
            "#",
            "x",
            "amp",
            "&#",
            "&lt;",
            "&not",
            "=",
            "9999999999",
            "D800",
            " ",
            "é",
            "€",
            "🌅",
            "\u{301}",
        ];
        // A fixed xorshift sequence: the same strings on every run.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..5_000 {
            let mut s = String::new();
            for _ in 0..12 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                s.push_str(PARTS[(state >> 32) as usize % PARTS.len()]);
            }
            let _ = unescape(&s);
        }
    }

    /// Of every `&` only as much is looked at as a name can have, and of a
    /// number each digit once. With more, this would take minutes.
    #[test]
    fn a_lot_of_text() {
        const MANY: usize = 1 << 20;
        for part in ["&", "&a", "&#", "&#x", "&amp", "&zzzzzzz"] {
            let text = part.repeat(MANY / part.len());
            let want = if part == "&amp" { "&" } else { part };
            let want = want.repeat(MANY / part.len());
            assert!(unescape(&text) == want, "{part}");
        }
        let long = format!("&{}", "a".repeat(MANY));
        assert!(unescape(&long) == long);
        let long = format!("&#{}", "1".repeat(MANY));
        assert_eq!(unescape(&long), "\u{fffd}");
    }
}
