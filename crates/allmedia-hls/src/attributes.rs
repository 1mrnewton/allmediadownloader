//! The attribute list most tags carry: `NAME=value,NAME="quoted, value"`.
//!
//! Reading a list never fails. A broken entry is skipped, and a value of the
//! wrong shape reads as absent, so one sloppy attribute does not cost the
//! caller the whole tag.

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
/// It borrows from the line it was read from and copies nothing.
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

    /// How many attributes were read.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when no attribute was read.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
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
}
