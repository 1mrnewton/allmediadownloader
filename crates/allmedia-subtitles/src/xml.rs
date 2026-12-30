//! Taking a TTML document apart: its tags and its text, one after the other.
//!
//! Nothing is refused. A document with one broken tag still has all its other
//! cues, so what is broken is marked as such and reading goes on behind it.
//! There are no declarations of entities either: one that is not known stands
//! for itself.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Token<'a> {
    Start(Tag<'a>),
    /// The name of an end tag as it is written.
    End(&'a str),
    /// Text with its entities.
    Text(&'a str),
    /// Text that has none.
    Data(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tag<'a> {
    /// The name as it is written, prefix included.
    pub(crate) name: &'a str,
    attributes: &'a str,
    /// Whether it ends in `/>`.
    pub(crate) is_empty: bool,
    /// Whether it cannot be told where the tag ends, or where its values do.
    pub(crate) is_broken: bool,
}

/// A name without its namespace prefix. What prefix a document picks for a
/// namespace is its own choice, and old documents have the wrong namespaces.
pub(crate) fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

impl<'a> Tag<'a> {
    pub(crate) fn attributes(&self) -> Attributes<'a> {
        Attributes {
            rest: self.attributes,
        }
    }

    /// Whether a byte that was no UTF-8 is in it, outside of the values.
    pub(crate) fn has_stray_byte(&self) -> bool {
        let mut quote = None;
        self.name
            .chars()
            .chain(self.attributes.chars())
            .any(|character| {
                match quote {
                    None if matches!(character, '"' | '\'') => quote = Some(character),
                    Some(open) if character == open => quote = None,
                    _ => {}
                }
                quote.is_none() && character == char::REPLACEMENT_CHARACTER
            })
    }
}

/// The attributes of a tag: names as written, and values with their entities.
/// What is not `name="value"` is passed over.
#[derive(Debug)]
pub(crate) struct Attributes<'a> {
    rest: &'a str,
}

impl<'a> Iterator for Attributes<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.rest = self.rest.trim_ascii_start();
            let name = name(self.rest);
            if name.is_empty() {
                // A sign that no attribute begins with.
                let mut characters = self.rest.chars();
                characters.next()?;
                self.rest = characters.as_str();
                continue;
            }
            self.rest = self.rest[name.len()..].trim_ascii_start();
            let Some(value) = self.rest.strip_prefix('=') else {
                continue;
            };
            let value = value.trim_ascii_start();
            let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                // Against the rules, but there is no doubt what is meant.
                let length = value.find(|c: char| c.is_ascii_whitespace());
                let (value, rest) = value.split_at(length.unwrap_or(value.len()));
                self.rest = rest;
                return Some((name, value));
            };
            let inside = &value[1..];
            let length = inside.find(quote).unwrap_or(inside.len());
            self.rest = inside.get(length + 1..).unwrap_or_default();
            return Some((name, &inside[..length]));
        }
    }
}

fn name(text: &str) -> &str {
    let ends = |c: char| c.is_ascii_whitespace() || "/>=<\"'".contains(c);
    &text[..text.find(ends).unwrap_or(text.len())]
}

#[derive(Debug)]
pub(crate) struct Tokens<'a> {
    text: &'a str,
    position: usize,
    /// Where the last token begins.
    token: usize,
    /// The line `counted_to` is on.
    line: usize,
    counted_to: usize,
    /// How many bytes were looked at, some of them twice.
    pub(crate) looked_at: usize,
}

impl<'a> Tokens<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self {
            text,
            position: if text.starts_with('\u{feff}') { 3 } else { 0 },
            token: 0,
            line: 1,
            counted_to: 0,
            looked_at: 0,
        }
    }

    /// The line the last token begins on. Counts on from the last call.
    pub(crate) fn line(&mut self) -> usize {
        let passed = &self.text.as_bytes()[self.counted_to..self.token];
        self.line += passed.iter().filter(|byte| **byte == b'\n').count();
        self.counted_to = self.token;
        self.line
    }

    /// Moves on by `length` bytes, or to the end.
    fn advance(&mut self, length: usize) {
        self.position = (self.position + length).min(self.text.len());
    }

    /// What is between `open`, which is next, and `close`. Without a `close`
    /// it is the rest of the text.
    fn enclosed(&mut self, open: usize, close: &str) -> &'a str {
        let rest = &self.text[self.position + open..];
        let length = rest.find(close).unwrap_or(rest.len());
        self.looked_at += length;
        self.advance(open + length + close.len());
        &rest[..length]
    }

    /// An end tag has nothing in it but its name. So the next tag ends it too,
    /// when its own end is missing.
    fn end_tag(&mut self) -> Token<'a> {
        let rest = &self.text[self.position + 2..];
        let length = rest.find(['<', '>']).unwrap_or(rest.len());
        self.looked_at += length;
        let is_closed = rest[length..].starts_with('>');
        self.advance(2 + length + usize::from(is_closed));
        Token::End(name(rest[..length].trim_ascii_start()))
    }

    fn start_tag(&mut self) -> Token<'a> {
        let rest = &self.text[self.position + 1..];
        let name = name(rest);
        let inside = &rest[name.len()..];
        let mut quote = None;
        let mut first_end = None;
        for (at, byte) in inside.bytes().enumerate() {
            match (byte, quote) {
                (b'>', None) => {
                    self.looked_at += at;
                    self.advance(1 + name.len() + at + 1);
                    let attributes = &inside[..at];
                    let without = attributes.strip_suffix('/');
                    return Token::Start(Tag {
                        name,
                        attributes: without.unwrap_or(attributes),
                        is_empty: without.is_some(),
                        is_broken: false,
                    });
                }
                (b'>', Some(_)) => {
                    first_end.get_or_insert(at + 1);
                }
                // No value may have one, so a quote is missing.
                (b'<', _) => {
                    first_end.get_or_insert(at);
                    self.looked_at += at;
                    break;
                }
                (b'"' | b'\'', None) => quote = Some(byte),
                (_, Some(open)) if byte == open => quote = None,
                _ => {}
            }
        }
        let end = first_end.unwrap_or(inside.len());
        self.advance(1 + name.len() + end);
        Token::Start(Tag {
            name,
            attributes: "",
            is_empty: false,
            is_broken: true,
        })
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let rest = &self.text[self.position..];
            if rest.is_empty() {
                return None;
            }
            self.token = self.position;
            let Some(tag) = rest.strip_prefix('<') else {
                let length = rest.find('<').unwrap_or(rest.len());
                self.looked_at += length;
                self.advance(length);
                return Some(Token::Text(&rest[..length]));
            };
            if rest.starts_with("<!--") {
                self.enclosed(4, "-->");
            } else if rest.starts_with("<![CDATA[") {
                return Some(Token::Data(self.enclosed(9, "]]>")));
            } else if tag.starts_with('?') {
                self.enclosed(2, "?>");
            } else if tag.starts_with('!') {
                // A DOCTYPE, perhaps with declarations in brackets.
                let head = self.enclosed(2, ">");
                if head.contains('[') && !head.contains(']') {
                    self.enclosed(0, "]");
                    self.enclosed(0, ">");
                }
            } else if tag.starts_with('/') {
                return Some(self.end_tag());
            } else if tag.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                return Some(self.start_tag());
            } else {
                self.looked_at += 1;
                self.advance(1);
                return Some(Token::Text("<"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<String> {
        Tokens::new(text)
            .map(|token| match token {
                Token::Start(tag) if tag.is_broken => format!("<{} BROKEN>", tag.name),
                Token::Start(tag) => {
                    let mut out = format!("<{}", tag.name);
                    for (name, value) in tag.attributes() {
                        out += &format!(" {name}={value}");
                    }
                    out + if tag.is_empty { "/>" } else { ">" }
                }
                Token::End(name) => format!("</{name}>"),
                Token::Text(text) => format!("text {text}"),
                Token::Data(text) => format!("data {text}"),
            })
            .collect()
    }

    #[test]
    fn tags_and_text() {
        assert_eq!(
            read(
                "\u{feff}<?xml version='1.0'?><!DOCTYPE tt [ <!ENTITY a \"b>\"> ]><!-- <p> -->\
                 <tt:p begin = \"1s\" x='a>\"b'\n>a &amp; b<br/><![CDATA[<i>]]></tt:p >"
            ),
            [
                "<tt:p begin=1s x=a>\"b>",
                "text a &amp; b",
                "<br/>",
                "data <i>",
                "</tt:p>"
            ]
        );
    }

    #[test]
    fn what_is_broken_ends_where_the_next_tag_begins() {
        for (text, wanted) in [
            (
                "<p a=\"1 b=\"2\">x</p>",
                vec!["<p BROKEN>", "text x", "</p>"],
            ),
            (
                "<p a=\"1<b>x</b>",
                vec!["<p BROKEN>", "<b>", "text x", "</b>"],
            ),
            ("<p a=1 b c='2'>", vec!["<p a=1 c=2>"]),
            ("<p a=", vec!["<p BROKEN>"]),
            ("1 < 2 <", vec!["text 1 ", "text <", "text  2 ", "text <"]),
            ("</p", vec!["</p>"]),
            ("</p<p>x", vec!["</p>", "<p>", "text x"]),
            ("</ p\n </b x>", vec!["</p>", "</b>"]),
            ("<!-- x", vec![]),
        ] {
            assert_eq!(read(text), wanted, "{text}");
        }
    }

    #[test]
    fn lines_are_counted_on() {
        let mut tokens = Tokens::new("<a>\n\n<b\n>\n");
        let mut lines = vec![];
        while tokens.next().is_some() {
            lines.push(tokens.line());
        }
        assert_eq!(lines, [1, 1, 3, 4]);
        assert_eq!(local("tts:color"), "color");
        assert_eq!(local("p"), "p");
    }
}
