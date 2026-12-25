//! The attribute list most tags carry: `NAME=value,NAME="quoted, value"`.
//!
//! Reading a list never fails. A broken entry is skipped, and a value of the
//! wrong shape reads as absent, so one sloppy attribute does not cost the
//! caller the whole tag.

use std::fmt;

/// One attribute's value, as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeValue<'a> {
    /// A value between double quotes, without the quotes. It may hold commas
    /// and equals signs.
    Quoted(&'a str),
    /// A bare value: a number, a hexadecimal sequence, a resolution or a word.
    Unquoted(&'a str),
}

impl<'a> AttributeValue<'a> {
    /// The text of the value, quoted or not.
    pub fn text(self) -> &'a str {
        match self {
            Self::Quoted(text) | Self::Unquoted(text) => text,
        }
    }
}

/// The attributes of one tag, in the order they were written.
///
/// It borrows from the line it was read from and copies nothing. [`parse`]
/// uses it for every tag it knows; it is public so a caller can read the
/// tags this crate skips.
///
/// ```
/// use allmedia_hls::{AttributeList, Resolution};
///
/// let list = AttributeList::parse(
///     r#"BANDWIDTH=2800000,RESOLUTION=1280x720,CODECS="avc1.64001f,mp4a.40.2",DEFAULT=YES"#,
/// );
/// assert_eq!(list.integer("BANDWIDTH"), Some(2_800_000));
/// assert_eq!(list.resolution("RESOLUTION"), Some(Resolution { width: 1280, height: 720 }));
/// assert_eq!(list.text("CODECS"), Some("avc1.64001f,mp4a.40.2"));
/// assert!(list.is_yes("DEFAULT"));
/// assert_eq!(list.text("MISSING"), None);
/// ```
///
/// [`parse`]: crate::parse
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AttributeList<'a> {
    items: Vec<(&'a str, AttributeValue<'a>)>,
}

impl<'a> AttributeList<'a> {
    /// Reads the text after a tag's colon.
    ///
    /// A quoted value runs to the next double quote, whatever is in between
    /// (HLS has no escape for a quote). Spaces around names and bare values
    /// are dropped. An entry with no `=` or no name is skipped, and a quote
    /// that never closes takes the rest of the line.
    pub fn parse(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let end = bytes.len();
        let mut items = Vec::new();
        let mut pos = 0;

        // Every index used to cut `text` sits on an ASCII byte or at its end,
        // so the cuts always fall between characters.
        while pos < end {
            let name_start = pos;
            while pos < end && bytes[pos] != b'=' && bytes[pos] != b',' {
                pos += 1;
            }
            let name = text[name_start..pos].trim();
            if pos >= end || bytes[pos] == b',' {
                pos += 1;
                continue;
            }
            pos += 1;
            while pos < end && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
                pos += 1;
            }

            let value = if pos < end && bytes[pos] == b'"' {
                let start = pos + 1;
                let close = text[start..].find('"').map_or(end, |at| start + at);
                pos = close + 1;
                // Anything between the closing quote and the comma is noise.
                while pos < end && bytes[pos] != b',' {
                    pos += 1;
                }
                AttributeValue::Quoted(&text[start..close])
            } else {
                let start = pos;
                while pos < end && bytes[pos] != b',' {
                    pos += 1;
                }
                AttributeValue::Unquoted(text[start..pos].trim())
            };
            pos += 1;

            if !name.is_empty() {
                items.push((name, value));
            }
        }
        Self { items }
    }

    /// The value of `name`. Names are case-sensitive. If a name is written
    /// twice, the first one counts.
    pub fn get(&self, name: &str) -> Option<AttributeValue<'a>> {
        self.items
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    }

    /// Every attribute, known or not, in the order written.
    pub fn iter(&self) -> impl Iterator<Item = (&'a str, AttributeValue<'a>)> + '_ {
        self.items.iter().copied()
    }

    /// The text of `name`, quoted or not. Use it for quoted strings and for
    /// enumerated words alike: a sloppy playlist quotes one and not the other.
    pub fn text(&self, name: &str) -> Option<&'a str> {
        self.get(name).map(AttributeValue::text)
    }

    /// `name` as a decimal integer. Anything but digits, or a number that
    /// does not fit 64 bits, reads as absent.
    pub fn integer(&self, name: &str) -> Option<u64> {
        decimal_integer(self.text(name)?)
    }

    /// `name` as a decimal number with an optional fraction and sign.
    /// Exponents, words such as `inf` and numbers too large for an `f64`
    /// read as absent.
    pub fn float(&self, name: &str) -> Option<f64> {
        decimal_float(self.text(name)?)
    }

    /// The digits of a hexadecimal value of `name`, without the `0x` or `0X`
    /// in front. Absent when the prefix is missing or a digit is not
    /// hexadecimal.
    pub fn hex(&self, name: &str) -> Option<&'a str> {
        hex_digits(self.text(name)?)
    }

    /// `name` as a picture size, `WIDTHxHEIGHT`.
    pub fn resolution(&self, name: &str) -> Option<Resolution> {
        let (width, height) = self.text(name)?.split_once(['x', 'X'])?;
        Some(Resolution {
            width: u32::try_from(decimal_integer(width)?).ok()?,
            height: u32::try_from(decimal_integer(height)?).ok()?,
        })
    }

    /// True when `name` is `YES`. `NO`, anything else and a missing
    /// attribute are all false.
    pub fn is_yes(&self, name: &str) -> bool {
        self.text(name) == Some("YES")
    }

    /// How many attributes were read.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when no attribute was read.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// A picture size in pixels, written `WIDTHxHEIGHT` in a playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Resolution {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl fmt::Display for Resolution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// Digits only, and the number must fit 64 bits. The length of the text
/// decides nothing: a number is never used to size anything.
pub(crate) fn decimal_integer(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// An optional minus sign, digits, and at most one point. The standard
/// number reader also takes `inf`, `nan` and exponents, which no playlist
/// may use, so the shape is checked first.
pub(crate) fn decimal_float(text: &str) -> Option<f64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let mut points = 0;
    let mut numerals = 0;
    for byte in digits.bytes() {
        match byte {
            b'0'..=b'9' => numerals += 1,
            b'.' => points += 1,
            _ => return None,
        }
    }
    if numerals == 0 || points > 1 {
        return None;
    }
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

/// The digits after `0x` or `0X`, if there is at least one and all are
/// hexadecimal.
pub(crate) fn hex_digits(text: &str) -> Option<&str> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(digits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs<'a>(list: &AttributeList<'a>) -> Vec<(&'a str, AttributeValue<'a>)> {
        list.iter().collect()
    }

    #[test]
    fn reads_bare_and_quoted_values() {
        let list = AttributeList::parse(r#"BANDWIDTH=1280000,CODECS="avc1.4d401f",NAME="Main""#);
        assert_eq!(
            pairs(&list),
            vec![
                ("BANDWIDTH", AttributeValue::Unquoted("1280000")),
                ("CODECS", AttributeValue::Quoted("avc1.4d401f")),
                ("NAME", AttributeValue::Quoted("Main")),
            ]
        );
        assert_eq!(list.len(), 3);
        assert!(!list.is_empty());
    }

    #[test]
    fn a_quoted_value_keeps_its_commas_and_equals_signs() {
        let list = AttributeList::parse(
            r#"CODECS="avc1.64001f,mp4a.40.2",URI="https://cdn.test/a?x=1,2&y=3",DEFAULT=YES"#,
        );
        assert_eq!(
            list.get("CODECS"),
            Some(AttributeValue::Quoted("avc1.64001f,mp4a.40.2"))
        );
        assert_eq!(
            list.get("URI"),
            Some(AttributeValue::Quoted("https://cdn.test/a?x=1,2&y=3"))
        );
        assert_eq!(list.get("DEFAULT"), Some(AttributeValue::Unquoted("YES")));
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn spaces_around_names_and_bare_values_are_dropped() {
        let list = AttributeList::parse(r#" TYPE = AUDIO , GROUP-ID = "aac" ,NAME="a b""#);
        assert_eq!(list.get("TYPE"), Some(AttributeValue::Unquoted("AUDIO")));
        assert_eq!(list.get("GROUP-ID"), Some(AttributeValue::Quoted("aac")));
        assert_eq!(list.get("NAME"), Some(AttributeValue::Quoted("a b")));
    }

    #[test]
    fn broken_entries_are_skipped() {
        let list = AttributeList::parse(r#"JUNK,,=5,A=1,,B"#);
        assert_eq!(pairs(&list), vec![("A", AttributeValue::Unquoted("1"))]);
    }

    #[test]
    fn an_open_quote_takes_the_rest_of_the_line() {
        let list = AttributeList::parse(r#"A=1,URI="seg,ment=1"#);
        assert_eq!(list.get("URI"), Some(AttributeValue::Quoted("seg,ment=1")));
    }

    #[test]
    fn noise_after_a_closing_quote_is_dropped() {
        let list = AttributeList::parse(r#"NAME="one"two,B=2"#);
        assert_eq!(list.get("NAME"), Some(AttributeValue::Quoted("one")));
        assert_eq!(list.get("B"), Some(AttributeValue::Unquoted("2")));
    }

    #[test]
    fn the_first_of_two_equal_names_counts() {
        let list = AttributeList::parse("A=1,A=2");
        assert_eq!(list.get("A"), Some(AttributeValue::Unquoted("1")));
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn empty_values_and_empty_text() {
        assert!(AttributeList::parse("").is_empty());
        let list = AttributeList::parse(r#"A=,B="""#);
        assert_eq!(list.get("A"), Some(AttributeValue::Unquoted("")));
        assert_eq!(list.get("B"), Some(AttributeValue::Quoted("")));
        assert_eq!(list.get("C"), None);
    }

    #[test]
    fn text_outside_ascii_is_cut_between_characters() {
        let list = AttributeList::parse(r#"NAME="Français, ‘été’",ÜBER=ja,LANGUAGE="fr""#);
        assert_eq!(
            list.get("NAME").map(AttributeValue::text),
            Some("Français, ‘été’")
        );
        assert_eq!(list.get("ÜBER").map(AttributeValue::text), Some("ja"));
        assert_eq!(list.get("LANGUAGE").map(AttributeValue::text), Some("fr"));
    }

    #[test]
    fn decimal_integers() {
        let list =
            AttributeList::parse("A=0,B=2560000,C=18446744073709551615,D=18446744073709551616");
        assert_eq!(list.integer("A"), Some(0));
        assert_eq!(list.integer("B"), Some(2_560_000));
        assert_eq!(list.integer("C"), Some(u64::MAX));
        assert_eq!(list.integer("D"), None, "one more than fits");
        assert_eq!(list.integer("E"), None, "absent");
    }

    #[test]
    fn integers_refuse_signs_fractions_and_words() {
        let list = AttributeList::parse("A=-1,B=+1,C=1.0,D=1e3,E=0x10,F=,G=ten,H=１２");
        for name in ["A", "B", "C", "D", "E", "F", "G", "H"] {
            assert_eq!(list.integer(name), None, "{name}");
        }
    }

    #[test]
    fn a_number_of_any_length_is_read_without_harm() {
        let digits = "9".repeat(100_000);
        let text = format!("A={digits},B={digits}.5,C=0x{digits}");
        let list = AttributeList::parse(&text);
        assert_eq!(list.integer("A"), None);
        assert_eq!(list.float("B"), None, "too large for an f64");
        assert_eq!(list.hex("C").map(str::len), Some(100_000));
    }

    #[test]
    fn decimal_floats() {
        let list = AttributeList::parse("A=29.97,B=60,C=-1.5,D=.5,E=5.,F=0.000");
        assert_eq!(list.float("A"), Some(29.97));
        assert_eq!(list.float("B"), Some(60.0));
        assert_eq!(list.float("C"), Some(-1.5));
        assert_eq!(list.float("D"), Some(0.5));
        assert_eq!(list.float("E"), Some(5.0));
        assert_eq!(list.float("F"), Some(0.0));
    }

    #[test]
    fn floats_refuse_words_exponents_and_stray_marks() {
        let list =
            AttributeList::parse("A=inf,B=NaN,C=1e5,D=1.2.3,E=-,F=.,G=,H=+1,I=1 000,J=infinity");
        for name in ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J"] {
            assert_eq!(list.float(name), None, "{name}");
        }
    }

    #[test]
    fn hexadecimal_values() {
        let list = AttributeList::parse("A=0x1F,B=0XaB09,C=1F,D=0x,E=0xZZ,F=\"0x10\"");
        assert_eq!(list.hex("A"), Some("1F"));
        assert_eq!(list.hex("B"), Some("aB09"));
        assert_eq!(list.hex("C"), None, "no prefix");
        assert_eq!(list.hex("D"), None, "no digits");
        assert_eq!(list.hex("E"), None, "not hexadecimal");
        assert_eq!(list.hex("F"), Some("10"), "quoted by mistake");
    }

    #[test]
    fn resolutions() {
        let list = AttributeList::parse(
            "A=1920x1080,B=640X360,C=1920,D=x1080,E=1920x,F=-1x5,G=99999999999x1",
        );
        assert_eq!(
            list.resolution("A"),
            Some(Resolution {
                width: 1920,
                height: 1080
            })
        );
        assert_eq!(
            list.resolution("B"),
            Some(Resolution {
                width: 640,
                height: 360
            })
        );
        for name in ["C", "D", "E", "F", "G"] {
            assert_eq!(list.resolution(name), None, "{name}");
        }
        assert_eq!(
            Resolution {
                width: 1280,
                height: 720
            }
            .to_string(),
            "1280x720"
        );
    }

    #[test]
    fn enumerated_words_and_yes() {
        let list =
            AttributeList::parse("TYPE=AUDIO,DEFAULT=YES,AUTOSELECT=NO,FORCED=\"YES\",ODD=yes");
        assert_eq!(list.text("TYPE"), Some("AUDIO"));
        assert!(list.is_yes("DEFAULT"));
        assert!(!list.is_yes("AUTOSELECT"));
        assert!(list.is_yes("FORCED"), "quoted by mistake");
        assert!(!list.is_yes("ODD"), "words are case-sensitive");
        assert!(!list.is_yes("MISSING"));
    }
}
