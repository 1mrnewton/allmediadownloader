//! Taking a TTML document apart: its tags and its text, one after the other.
//!
//! Nothing is refused. A document with one broken tag still has all its other
//! cues, so what is broken is marked as such and reading goes on behind it.
//! There are no declarations of entities either: one that is not known stands
//! for itself.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Token<'a> {
    Start(Tag<'a>),
    End {
        /// The name as it is written.
        name: &'a str,
        /// Whether nothing but the name is in it.
        is_clean: bool,
    },
    /// Text with its entities.
    Text(&'a str),
    /// Text that has none.
    Data(&'a str),
    /// A comment, a CDATA section or an instruction whose end is missing, or a
    /// declaration where none may be. Words may have been lost in it.
    Broken,
}

/// The cue that the next token is in. Its end is as far as a comment or a
/// CDATA section in it can go: what closes one further on is the mark of
/// another, or words.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Around {
    #[default]
    NoCue,
    Paragraph,
    /// A span with times of its own, which ends before its paragraph does.
    Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tag<'a> {
    /// The name as it is written, prefix included.
    pub(crate) name: &'a str,
    attributes: &'a str,
    /// What stands in a broken tag, which may be attributes or words.
    lost: &'a str,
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
        Attributes::of(self.attributes)
    }

    /// Whether it is broken and had something to say about times.
    pub(crate) fn has_lost_times(&self) -> bool {
        ["begin", "end", "dur", "timeContainer", "Rate", "Multiplier"]
            .iter()
            .any(|word| {
                let mut behind = self.lost.split(word).skip(1).map(str::trim_ascii_start);
                // The name of a style may have such a word in it, and what is
                // damaged may be the `=`.
                behind.any(|behind| behind.is_empty() || behind.starts_with('='))
            })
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

impl<'a> Attributes<'a> {
    /// Those in any text, which may be what is left of a tag.
    pub(crate) fn of(text: &'a str) -> Self {
        Self { rest: text }
    }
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

const COMMENT: &str = "<!--";
const DATA: &str = "<![CDATA[";

#[derive(Debug)]
pub(crate) struct Tokens<'a> {
    text: &'a str,
    position: usize,
    /// To be kept up to date by whoever takes the tokens.
    pub(crate) around: Around,
    /// Whether there has been a start tag. Behind it is no DOCTYPE.
    has_begun: bool,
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
            around: Around::NoCue,
            has_begun: false,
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

    /// The last token as it is written.
    pub(crate) fn written(&self) -> &'a str {
        &self.text[self.token..self.position]
    }

    /// Moves on by `length` bytes, or to the end.
    fn advance(&mut self, length: usize) {
        self.position = (self.position + length).min(self.text.len());
    }

    /// Takes what is between `open`, which is next, and `close`. Takes nothing
    /// when the `close` is missing. It also is when there is one, but behind
    /// another `open` or the end of the cue: then it belongs to something else.
    ///
    /// The search ends at the next `open`, so none is searched for its end
    /// twice, however many there are.
    fn enclosed(&mut self, open: &str, close: &str) -> Option<&'a str> {
        let inside = self.position + open.len();
        let rest = &self.text[inside..];
        self.looked_at += open.len();
        for (at, byte) in rest.bytes().enumerate() {
            let here = &rest.as_bytes()[at..];
            if here.starts_with(close.as_bytes()) {
                self.looked_at += at;
                self.position = inside + at + close.len();
                return Some(&rest[..at]);
            }
            if byte == b'<' && (here.starts_with(open.as_bytes()) || self.ends_cue(&rest[at..])) {
                self.looked_at += at;
                return None;
            }
        }
        self.looked_at += rest.len();
        None
    }

    /// Whether the cue is over at this tag, be it its own end or the beginning
    /// of the next.
    fn ends_cue(&self, tag: &str) -> bool {
        let wanted: &[&str] = match self.around {
            Around::NoCue => return false,
            Around::Paragraph => &["p"],
            Around::Span => &["p", "span"],
        };
        let inside = &tag[1..];
        wanted.contains(&local(name(inside.strip_prefix('/').unwrap_or(inside))))
    }

    /// What is from `open` bytes further on up to the next tag.
    fn up_to_tag(&mut self, open: usize) -> &'a str {
        let rest = &self.text[self.position + open..];
        let length = rest.find('<').unwrap_or(rest.len());
        self.looked_at += open + length;
        &rest[..length]
    }

    /// Passes over `<?...?>`, and says whether it has its end. There is no `<`
    /// in the ones that are found in subtitles, so one is the next tag.
    fn instruction(&mut self) -> bool {
        let inside = self.up_to_tag(2);
        if let Some(length) = inside.find("?>") {
            self.advance(2 + length + 2);
            return true;
        }
        // Perhaps it was a start tag. Then words are behind it.
        self.advance(2 + inside.find('>').map_or(inside.len(), |at| at + 1));
        false
    }

    /// Passes over `<!...>`, or over what there is of it.
    fn declaration(&mut self) {
        let inside = self.up_to_tag(2);
        self.advance(2 + inside.find('>').map_or(inside.len(), |at| at + 1));
    }

    /// Passes over a DOCTYPE, perhaps with declarations in brackets. At the
    /// latest it ends where the document begins.
    fn doctype(&mut self) {
        let rest = &self.text[self.position + 2..];
        let mut at = rest.find(['[', '<', '>']).unwrap_or(rest.len());
        if rest[at..].starts_with('[') {
            at += 1;
            while let Some(next) = rest[at..].find([']', '<']) {
                at += next;
                if let Some(behind) = rest[at..].strip_prefix(']') {
                    let end = behind.trim_ascii_start();
                    if end.starts_with('>') {
                        at = rest.len() - end.len();
                        break;
                    }
                } else if local(name(&rest[at + 1..])) == "tt" {
                    break;
                }
                at += 1;
            }
            if !rest[at..].starts_with(['<', '>']) {
                at = rest.len();
            }
        }
        self.looked_at += at;
        self.advance(2 + at + usize::from(rest[at..].starts_with('>')));
    }

    /// An end tag has nothing in it but its name. So the next tag ends it too,
    /// when its own end is missing.
    fn end_tag(&mut self) -> Token<'a> {
        let rest = &self.text[self.position + 2..];
        let length = rest.find(['<', '>']).unwrap_or(rest.len());
        self.looked_at += length;
        let is_closed = rest[length..].starts_with('>');
        self.advance(2 + length + usize::from(is_closed));
        let inside = rest[..length].trim_ascii();
        let name = name(inside);
        Token::End {
            name,
            is_clean: name.len() == inside.len(),
        }
    }

    fn start_tag(&mut self) -> Token<'a> {
        self.has_begun = true;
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
                        lost: "",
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
            lost: &inside[..end],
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
            if rest.starts_with(COMMENT) {
                if self.enclosed(COMMENT, "-->").is_none() {
                    // What it says was not for the screen.
                    let length = self.up_to_tag(COMMENT.len()).len();
                    self.advance(COMMENT.len() + length);
                    return Some(Token::Broken);
                }
            } else if rest.starts_with(DATA) {
                if let Some(words) = self.enclosed(DATA, "]]>") {
                    return Some(Token::Data(words));
                }
                // What it says was.
                self.advance(DATA.len());
                return Some(Token::Broken);
            } else if tag.starts_with('?') {
                if !self.instruction() {
                    return Some(Token::Broken);
                }
            } else if tag.starts_with('!') {
                let name = tag.get(1..8).unwrap_or_default();
                if self.has_begun || !name.eq_ignore_ascii_case("DOCTYPE") {
                    self.declaration();
                    return Some(Token::Broken);
                }
                self.doctype();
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
        read_around(text, Around::NoCue)
    }

    fn read_around(text: &str, around: Around) -> Vec<String> {
        let mut tokens = Tokens::new(text);
        tokens.around = around;
        tokens
            .map(|token| match token {
                Token::Start(tag) if tag.is_broken => format!("<{} BROKEN>", tag.name),
                Token::Start(tag) => {
                    let mut out = format!("<{}", tag.name);
                    for (name, value) in tag.attributes() {
                        out += &format!(" {name}={value}");
                    }
                    out + if tag.is_empty { "/>" } else { ">" }
                }
                Token::End { name, is_clean } => {
                    format!("</{name}{}>", if is_clean { "" } else { " .." })
                }
                Token::Broken => "BROKEN".to_owned(),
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
            ("</ p\n </b x>", vec!["</p>", "</b ..>"]),
            ("<!-- x", vec!["BROKEN"]),
        ] {
            assert_eq!(read(text), wanted, "{text}");
        }
    }

    /// Only the mark itself is lost, or what is up to the next tag.
    #[test]
    fn what_has_no_end_does_not_take_the_rest() {
        for (text, wanted) in [
            ("a<!-- x -><b>", vec!["text a", "BROKEN", "<b>"]),
            ("<!-- x <!-- y --><b>", vec!["BROKEN", "<b>"]),
            ("<!-- <p>x</p> --><b>", vec!["<b>"]),
            ("<![CDATA[x]>y<b>", vec!["BROKEN", "text x]>y", "<b>"]),
            (
                "<![CDATA[x<![CDATA[<y>]]>",
                vec!["BROKEN", "text x", "data <y>"],
            ),
            ("<?x y>z<b>", vec!["BROKEN", "text z", "<b>"]),
            ("<?x y<b>?>", vec!["BROKEN", "<b>", "text ?>"]),
            ("<!x y<b>", vec!["BROKEN", "<b>"]),
            ("<![CDAT[x]]>y", vec!["BROKEN", "text y"]),
            ("<!", vec!["BROKEN"]),
            ("<?", vec!["BROKEN"]),
            ("<!DOCTYPE tt<tt>", vec!["<tt>"]),
            (
                "<!DOCTYPE tt [<!ENTITY a ']'>]<x:tt>]>",
                vec!["<x:tt>", "text ]>"],
            ),
            ("<!DOCTYPE tt [<!ENTITY a ']'>] ><tt>", vec!["<tt>"]),
            ("<!DOCTYPE tt [ <x> ] ", vec![]),
            ("<tt><!DOCTYPE x [<b>", vec!["<tt>", "BROKEN", "<b>"]),
        ] {
            assert_eq!(read(text), wanted, "{text}");
        }
    }

    #[test]
    fn nothing_reaches_out_of_a_cue() {
        let whole = "a<!-- <span></span> -->b";
        assert_eq!(read_around(whole, Around::Paragraph), ["text a", "text b"]);
        for (text, around) in [
            ("<!-- x</p><q>a --> b", Around::Paragraph),
            ("<!-- x</tt:p><q>a --> b", Around::Paragraph),
            ("<!-- x<p a='1'><q>a --> b", Around::Span),
            ("<!-- x</span><q>a --> b", Around::Span),
            ("<!-- x<span><q>a --> b", Around::Span),
        ] {
            let tokens = read_around(text, around);
            assert_eq!(tokens[0], "BROKEN", "{text}");
            assert_eq!(tokens[2..], ["<q>", "text a --> b"], "{text}");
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
