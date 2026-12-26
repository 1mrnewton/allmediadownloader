//! A small XML reader: what a manifest uses, and nothing that could make a
//! short text large.
//!
//! The elements are kept in one flat list, linked by index. Nothing here
//! calls itself, so depth costs no stack, neither while reading nor when
//! the document is dropped. Names and values stay in the text, and only their
//! places in it are kept, unless an entity had to be replaced.
//!
//! A text can consist of little but the shortest elements there are, so what
//! is kept for each is kept small.

use std::borrow::Cow;
use std::num::NonZeroU32;

use crate::Limits;
use crate::error::DashError;
use crate::room::Room;

/// The elements of a text, in the order their start tags appear. The first
/// is the root.
///
/// Every element and every attribute is kept until the manifest is made from
/// them, so [`Limits::max_elements`] and [`Limits::max_attributes`] bound how
/// much memory that takes. All else counts in the [`Room`] of the manifest.
///
/// No text is longer than 32 bits can count, so neither is anything in it.
#[derive(Debug)]
pub(crate) struct Document<'a> {
    text: &'a str,
    elements: Vec<Element>,
    attributes: Vec<Attribute>,
    /// The pieces of text inside the elements.
    pieces: Vec<Piece>,
    /// The values and pieces that are not what they are written like, one
    /// after the other.
    replaced: String,
}

#[derive(Debug)]
struct Element {
    /// The name without its namespace prefix.
    name: Span,
    line: u32,
    /// Where the element's attributes are in the document's list.
    first_attribute: u32,
    attribute_count: u32,
    /// The first piece of the text directly inside the element, without its
    /// children's.
    first_piece: Place,
    /// Indexes into the document's list. The root is nobody's child, so 0
    /// says "none".
    first_child: u32,
    next_sibling: u32,
}

/// An attribute is looked up again for every encoding below it, so where its
/// name and its value are is found once, while reading. A look-up goes over
/// nothing else of the text.
#[derive(Debug)]
struct Attribute {
    /// Where the name without its namespace prefix begins.
    name_start: u32,
    /// No name is longer than [`Limits::MAX_NAME_BYTES`].
    name_length: u8,
    has_prefix: bool,
    /// Whether the value is among the replaced ones, and not in the text.
    is_replaced: bool,
    /// The value without the spaces around it.
    value: Span,
}

/// Text between two tags, comments or other marks.
#[derive(Debug)]
struct Piece {
    place: Span,
    /// Whether it is among the replaced ones, and not in the text.
    is_replaced: bool,
    /// The next one inside the same element.
    next: Place,
}

/// A part of the text.
#[derive(Debug, Clone, Copy)]
struct Span {
    start: u32,
    length: u32,
}

impl Span {
    /// The part of this length that ends here.
    fn ending_at(end: usize, length: usize) -> Self {
        Self {
            start: (end - length) as u32,
            length: length as u32,
        }
    }

    /// Without the spaces around it. `text` is what is here.
    fn trimmed(self, text: &str) -> Self {
        let from_start = text.trim_start();
        Self {
            start: self.start + (text.len() - from_start.len()) as u32,
            length: from_start.trim_end().len() as u32,
        }
    }

    fn of(self, text: &str) -> &str {
        &text[self.start as usize..][..self.length as usize]
    }
}

/// A place in one of the document's lists, or none.
#[derive(Debug, Clone, Copy, Default)]
struct Place(Option<NonZeroU32>);

impl Place {
    /// The place of the last entry of a list with `length` entries.
    fn last_of(length: usize) -> Self {
        Self(NonZeroU32::new(length as u32))
    }

    fn index(self) -> Option<usize> {
        self.0.map(|place| place.get() as usize - 1)
    }
}

impl Attribute {
    fn name<'a>(&self, text: &'a str) -> &'a str {
        &text[self.name_start as usize..][..usize::from(self.name_length)]
    }
}

impl<'a> Document<'a> {
    pub(crate) fn root(&self) -> Node<'_, 'a> {
        Node {
            document: self,
            index: 0,
        }
    }

    /// What is at a place in the text, or among what was replaced in it.
    fn at(&self, place: Span, is_replaced: bool) -> &str {
        place.of(if is_replaced {
            &self.replaced
        } else {
            self.text
        })
    }

    /// Every element, in document order.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = Node<'_, 'a>> {
        (0..self.elements.len()).map(|index| Node {
            document: self,
            index,
        })
    }
}

/// One element of a document.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Node<'d, 'a> {
    document: &'d Document<'a>,
    index: usize,
}

impl<'d, 'a> Node<'d, 'a> {
    fn element(self) -> &'d Element {
        &self.document.elements[self.index]
    }

    pub(crate) fn is(self, name: &str) -> bool {
        self.element().name.of(self.document.text) == name
    }

    /// The line the start tag begins on.
    pub(crate) fn line(self) -> usize {
        self.element().line as usize
    }

    fn attributes(self) -> &'d [Attribute] {
        let element = self.element();
        let first = element.first_attribute as usize;
        &self.document.attributes[first..][..element.attribute_count as usize]
    }

    /// An attribute of the manifest's own vocabulary, which is written
    /// without a prefix. Spaces around the value are cut; an empty value
    /// counts as none.
    pub(crate) fn attribute(self, name: &str) -> Option<&'d str> {
        self.find(name, false)
    }

    /// An attribute of another vocabulary, by its local name: whatever
    /// prefix the text chose for the namespace.
    pub(crate) fn foreign_attribute(self, name: &str) -> Option<&'d str> {
        self.find(name, true)
    }

    fn find(self, name: &str, prefixed: bool) -> Option<&'d str> {
        let document = self.document;
        let attribute = self.attributes().iter().find(|attribute| {
            attribute.has_prefix == prefixed && attribute.name(document.text) == name
        })?;
        let value = document.at(attribute.value, attribute.is_replaced);
        Some(value).filter(|value| !value.is_empty())
    }

    /// The text directly inside the element, without spaces around it. It is
    /// put together here when it is in several pieces.
    pub(crate) fn text(self) -> Cow<'d, str> {
        let mut pieces = self.pieces();
        let first = pieces.next().unwrap_or_default();
        let Some(second) = pieces.next() else {
            return Cow::Borrowed(first.trim());
        };
        let mut whole = [first, second].concat();
        whole.extend(pieces);
        whole.truncate(whole.trim_end().len());
        whole.drain(..whole.len() - whole.trim_start().len());
        Cow::Owned(whole)
    }

    fn pieces(self) -> impl Iterator<Item = &'d str> {
        let document = self.document;
        let mut next = self.element().first_piece;
        std::iter::from_fn(move || {
            let piece = &document.pieces[next.index()?];
            next = piece.next;
            Some(document.at(piece.place, piece.is_replaced))
        })
    }

    pub(crate) fn children(self) -> impl Iterator<Item = Node<'d, 'a>> {
        let document = self.document;
        let mut next = self.element().first_child;
        std::iter::from_fn(move || {
            let index = next as usize;
            if index == 0 {
                return None;
            }
            next = document.elements[index].next_sibling;
            Some(Node { document, index })
        })
    }

    /// The children with this name.
    pub(crate) fn all(self, name: &str) -> impl Iterator<Item = Node<'d, 'a>> {
        self.children().filter(move |child| child.is(name))
    }

    /// The first child with this name.
    pub(crate) fn first(self, name: &str) -> Option<Node<'d, 'a>> {
        self.children().find(|child| child.is(name))
    }
}

/// Reads a text up to the end of its root element, which must be called
/// `root`. What follows the root is not looked at. `room` is that for a
/// manifest with this text: what is copied out of the text is counted there,
/// and the pieces of text.
pub(crate) fn read<'a>(
    text: &'a str,
    root: &str,
    room: &mut Room<'_>,
) -> Result<Document<'a>, DashError> {
    if u32::try_from(text.len()).is_err() {
        return Err(DashError::LinksTooLarge {
            limit: u32::MAX.into(),
        });
    }
    Reader {
        text,
        position: text.len() - text.trim_start_matches('\u{feff}').len(),
        line: 1,
        counted_to: 0,
        limits: room.limits,
        room,
        document: Document {
            text,
            elements: Vec::new(),
            attributes: Vec::new(),
            pieces: Vec::new(),
            replaced: String::new(),
        },
        open: Vec::new(),
    }
    .read(root)
}

struct Reader<'a, 'l, 'r> {
    text: &'a str,
    /// Where reading goes on. Always at a character boundary.
    position: usize,
    /// The line `counted_to` is on.
    line: usize,
    counted_to: usize,
    limits: &'l Limits,
    room: &'r mut Room<'l>,
    document: Document<'a>,
    /// The elements that have not ended yet, outermost first.
    open: Vec<Open<'a>>,
}

struct Open<'a> {
    index: usize,
    /// The name as written, prefix included: the end tag must repeat it.
    name: &'a str,
    /// 0 while there is none.
    last_child: usize,
    last_piece: Place,
}

impl<'a> Reader<'a, '_, '_> {
    fn read(mut self, root: &str) -> Result<Document<'a>, DashError> {
        loop {
            let rest = &self.text[self.position..];
            let Some(before) = rest.find('<') else {
                return Err(if self.open.is_empty() {
                    DashError::NotAManifest
                } else {
                    self.position = self.text.len();
                    self.invalid("the text ends inside an element")
                });
            };
            self.position += before;
            self.add_text(&rest[..before], self.position, true)?;

            let rest = &rest[before..];
            if rest.starts_with("<!--") {
                self.skip_past(4, "-->", "a comment does not end")?;
            } else if rest.starts_with("<![CDATA[") {
                let inside = self.skip_past(9, "]]>", "a CDATA section does not end")?;
                self.add_text(inside, self.position - "]]>".len(), false)?;
            } else if rest.starts_with("<?") {
                self.skip_past(2, "?>", "a processing instruction does not end")?;
            } else if rest.starts_with("<!") {
                let keyword = rest.as_bytes().get(2..9);
                return Err(
                    if keyword.is_some_and(|word| word.eq_ignore_ascii_case(b"DOCTYPE")) {
                        DashError::Doctype {
                            line: self.line_here(),
                        }
                    } else {
                        self.invalid("a declaration does not belong here")
                    },
                );
            } else if rest.starts_with("</") {
                let name = self.skip_past(2, ">", "an end tag does not end")?;
                if self.open.pop().map(|open| open.name) != Some(name.trim_end()) {
                    return Err(self.invalid("an end tag does not match its start tag"));
                }
            } else {
                self.start_tag(root)?;
            }

            if self.open.is_empty() && !self.document.elements.is_empty() {
                return Ok(self.document);
            }
        }
    }

    /// The line `position` is on. Counts on from the last call, so the whole
    /// text is counted once.
    fn line_here(&mut self) -> usize {
        let passed = &self.text.as_bytes()[self.counted_to..self.position];
        self.line += passed.iter().filter(|byte| **byte == b'\n').count();
        self.counted_to = self.position;
        self.line
    }

    fn invalid(&mut self, reason: &'static str) -> DashError {
        DashError::InvalidXml {
            line: self.line_here(),
            reason,
        }
    }

    /// Moves past the next `close`, which is looked for `skip` bytes on, and
    /// gives what lies between.
    fn skip_past(
        &mut self,
        skip: usize,
        close: &str,
        reason: &'static str,
    ) -> Result<&'a str, DashError> {
        let from = self.position + skip;
        let Some(length) = self.text[from..].find(close) else {
            return Err(self.invalid(reason));
        };
        self.position = from + length + close.len();
        Ok(&self.text[from..from + length])
    }

    /// Adds text to the innermost open element: `raw`, which ends at `end`.
    fn add_text(&mut self, raw: &str, end: usize, entities: bool) -> Result<(), DashError> {
        let blank = raw.trim_ascii().is_empty();
        let Some(open) = self.open.last_mut() else {
            // Nothing but space may come before the root.
            return if blank {
                Ok(())
            } else {
                Err(DashError::NotAManifest)
            };
        };
        // The space between child elements is not worth keeping.
        let before = open.last_piece.index();
        if raw.is_empty() || (blank && before.is_none()) {
            return Ok(());
        }
        let pieces = &mut self.document.pieces;
        let place = Place::last_of(pieces.len() + 1);
        open.last_piece = place;
        let first = &mut self.document.elements[open.index].first_piece;
        if let Some(before) = before {
            // A text in several pieces is copied when it is asked for.
            if first.index() == Some(before) {
                self.room.grown(pieces[before].place.length as usize)?;
            }
            self.room.grown(raw.len())?;
            pieces[before].next = place;
        } else {
            *first = place;
        }
        let is_replaced = entities && raw.contains('&');
        let piece = Piece {
            place: if is_replaced {
                self.replace(raw, end)?
            } else {
                Span::ending_at(end, raw.len())
            },
            is_replaced,
            next: Place::default(),
        };
        self.room.push(&mut self.document.pieces, piece)
    }

    /// Keeps `raw`, which ends at `end`, with its entities replaced. The place
    /// is that among the replaced ones.
    fn replace(&mut self, raw: &str, end: usize) -> Result<Span, DashError> {
        self.room.grown(raw.len())?;
        let replaced = &mut self.document.replaced;
        let start = replaced.len();
        if let Err(at) = replace_entities(raw, replaced) {
            self.position = end - raw.len() + at;
            return Err(self.invalid("an entity that is not defined"));
        }
        Ok(Span::ending_at(replaced.len(), replaced.len() - start))
    }

    fn start_tag(&mut self, root: &str) -> Result<(), DashError> {
        let line = self.line_here();
        self.position += 1;
        let name = self.name();
        if name.is_empty() {
            return Err(self.invalid("a < that begins no tag"));
        }
        let (_, local) = split_name(name);
        if self.open.is_empty() && local != root {
            return Err(DashError::NotAManifest);
        }
        if self.open.len() >= self.limits.max_depth {
            return Err(DashError::TooDeep {
                limit: self.limits.max_depth,
            });
        }
        if self.document.elements.len() >= self.limits.max_elements {
            return Err(DashError::TooManyElements {
                limit: self.limits.max_elements,
            });
        }

        let index = self.document.elements.len();
        let first_attribute = self.document.attributes.len();
        let name_kept = Span::ending_at(self.position, local.len());
        let ended = loop {
            self.skip_space();
            match self.text.as_bytes().get(self.position) {
                None => return Err(self.invalid("the text ends inside a tag")),
                Some(b'>') => {
                    self.position += 1;
                    break false;
                }
                Some(b'/') => {
                    if !self.text[self.position..].starts_with("/>") {
                        return Err(self.invalid("a / inside a tag"));
                    }
                    self.position += 2;
                    break true;
                }
                Some(_) => self.attribute(first_attribute, line)?,
            }
        };

        self.document.elements.push(Element {
            name: name_kept,
            line: line as u32,
            first_attribute: first_attribute as u32,
            // No more than `Limits::MAX_ATTRIBUTES`.
            attribute_count: (self.document.attributes.len() - first_attribute) as u32,
            first_piece: Place::default(),
            first_child: 0,
            next_sibling: 0,
        });
        if let Some(parent) = self.open.last_mut() {
            if parent.last_child == 0 {
                self.document.elements[parent.index].first_child = index as u32;
            } else {
                self.document.elements[parent.last_child].next_sibling = index as u32;
            }
            parent.last_child = index;
        }
        if !ended {
            self.open.push(Open {
                index,
                name,
                last_child: 0,
                last_piece: Place::default(),
            });
        }
        Ok(())
    }

    /// Reads one `name="value"`. `first` is where the attributes of this
    /// element begin, `line` where its tag does.
    fn attribute(&mut self, first: usize, line: usize) -> Result<(), DashError> {
        let from = self.position;
        let name = self.name();
        let name_end = self.position;
        self.skip_space();
        if name.is_empty() || !self.text[self.position..].starts_with('=') {
            return Err(self.invalid("an attribute is not written name=\"value\""));
        }
        self.position += 1;
        self.skip_space();
        let quote = match self.text.as_bytes().get(self.position) {
            Some(b'"') => "\"",
            Some(b'\'') => "'",
            _ => return Err(self.invalid("an attribute's value is not in quotes")),
        };
        let space = self.position - name_end - 1;
        for (length, what) in [
            (name.len(), "the name of an attribute"),
            (space, "the space around the = of an attribute"),
        ] {
            if length > Limits::MAX_NAME_BYTES {
                self.position = from;
                let line = self.line_here();
                return Err(DashError::NameTooLong { line, what });
            }
        }
        let raw = self.skip_past(1, quote, "an attribute's value does not end")?;
        if raw.contains('<') {
            return Err(self.invalid("a < inside an attribute's value"));
        }
        if raw.len() > self.limits.max_attribute_bytes
            || self.document.attributes.len() - first >= Limits::MAX_ATTRIBUTES
        {
            return Err(DashError::AttributesTooLarge { line });
        }

        let (prefix, local) = split_name(name);
        if prefix == Some("xmlns") || name == "xmlns" {
            return Ok(());
        }
        if self.document.attributes.len() >= self.limits.max_attributes {
            return Err(DashError::TooManyAttributes {
                limit: self.limits.max_attributes,
            });
        }
        let text = self.text;
        let twice = |other: &Attribute| !other.has_prefix && other.name(text) == local;
        if prefix.is_none() && self.document.attributes[first..].iter().any(twice) {
            return Err(self.invalid("an attribute is written twice"));
        }
        // The quote is behind it.
        let end = self.position - 1;
        let is_replaced = raw.contains('&');
        let value = if is_replaced {
            self.replace(raw, end)?
        } else {
            Span::ending_at(end, raw.len())
        };
        let value = value.trimmed(self.document.at(value, is_replaced));
        self.document.attributes.push(Attribute {
            name_start: (name_end - local.len()) as u32,
            name_length: local.len() as u8,
            has_prefix: prefix.is_some(),
            is_replaced,
            value,
        });
        Ok(())
    }

    /// Takes a name: everything up to a character that cannot be in one.
    fn name(&mut self) -> &'a str {
        let rest = &self.text[self.position..];
        let ends = |c: char| c.is_ascii_whitespace() || "/>=<\"'".contains(c);
        let name = &rest[..rest.find(ends).unwrap_or(rest.len())];
        self.position += name.len();
        name
    }

    fn skip_space(&mut self) {
        let rest = &self.text[self.position..];
        self.position += rest.len() - rest.trim_ascii_start().len();
    }
}

/// Adds `raw` to `text` with the five named entities and numeric references
/// replaced, once: what comes out is not looked at again, and is never longer
/// than what went in. An error is where in `raw` an entity stands that is not
/// defined.
///
/// An `&` that begins no entity stands for itself. Links are often written
/// with a bare `&`, and there is only one thing it can mean.
fn replace_entities(raw: &str, text: &mut String) -> Result<(), usize> {
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        text.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let ends = |c: char| !(c.is_ascii_alphanumeric() || c == '#');
        let name = &rest[..rest.find(ends).unwrap_or(rest.len())];
        if name.is_empty() || !rest[name.len()..].starts_with(';') {
            text.push('&');
            continue;
        }
        let Some(character) = entity(name) else {
            return Err(raw.len() - rest.len() - 1);
        };
        text.push(character);
        rest = &rest[name.len() + 1..];
    }
    text.push_str(rest);
    Ok(())
}

/// `prefix:local`, or a name without a prefix.
fn split_name(name: &str) -> (Option<&str>, &str) {
    match name.split_once(':') {
        Some((prefix, local)) => (Some(prefix), local),
        None => (None, name),
    }
}

/// What stands between `&` and `;`.
fn entity(name: &str) -> Option<char> {
    let number = match name {
        "amp" => return Some('&'),
        "lt" => return Some('<'),
        "gt" => return Some('>'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        _ => name.strip_prefix('#')?,
    };
    let (digits, radix) = match number.strip_prefix('x') {
        Some(digits) => (digits, 16),
        None => (number, 10),
    };
    let code = u32::from_str_radix(digits, radix).ok()?;
    char::from_u32(code).filter(|character| *character != '\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Document<'_>, DashError> {
        read_with(text, &Limits::default())
    }

    fn read_with<'a>(text: &'a str, limits: &Limits) -> Result<Document<'a>, DashError> {
        super::read(text, "MPD", &mut Room::new(limits, text)?)
    }

    fn invalid(text: &str) -> (usize, &'static str) {
        match read(text) {
            Err(DashError::InvalidXml { line, reason }) => (line, reason),
            other => panic!("{text:?}: expected invalid XML, got {other:?}"),
        }
    }

    #[test]
    fn elements_attributes_and_text() {
        let document = read(
            "\u{feff}<?xml version='1.0'?>\n<!-- <Not/> an element -->\n\
             <MPD type=\"static\" a = 'say \"hi\"'\n b=\"it's\">\n\
             <Period/><Period id='2'><BaseURL> a/ </BaseURL></Period >\n</MPD>\ntrailing <junk",
        )
        .unwrap();
        let root = document.root();
        assert_eq!(root.line(), 3);
        assert_eq!(root.attribute("type"), Some("static"));
        assert_eq!(root.attribute("a"), Some("say \"hi\""));
        assert_eq!(root.attribute("b"), Some("it's"));
        assert_eq!(root.attribute("c"), None);
        assert_eq!(root.text(), "");
        let periods: Vec<_> = root.all("Period").collect();
        assert_eq!(periods.len(), 2);
        assert_eq!(periods[1].line(), 5);
        assert_eq!(periods[1].first("BaseURL").unwrap().text(), "a/");
        assert_eq!(document.nodes().count(), 4);
    }

    #[test]
    fn names_are_compared_without_their_prefix() {
        let document = read(
            "<m:MPD xmlns:m='urn:mpeg:dash:schema:mpd:2011' xmlns='x' xmlns:x='y'>\
             <m:Period x:href='far' href='near' m:start='1'/></m:MPD>",
        )
        .unwrap();
        let period = document.root().first("Period").unwrap();
        assert_eq!(period.attribute("href"), Some("near"));
        assert_eq!(period.foreign_attribute("href"), Some("far"));
        // An attribute with a prefix belongs to another vocabulary.
        assert_eq!(period.attribute("start"), None);
        assert_eq!(document.root().foreign_attribute("x"), None);
    }

    #[test]
    fn entities_and_cdata() {
        let document = read(
            "<MPD a='&lt;&gt;&amp;&quot;&apos;&#65;&#x42;'>x&amp;amp;y<!-- c -->z\
             <![CDATA[<&amp;>]]><?p i?>!</MPD>",
        )
        .unwrap();
        assert_eq!(document.root().attribute("a"), Some("<>&\"'AB"));
        // Replaced once: "&amp;amp;" is "&amp;", not "&".
        assert_eq!(document.root().text(), "x&amp;yz<&amp;>!");
    }

    /// Each element has the text directly inside it, whatever stands between
    /// the pieces, and spaces are cut only around the whole.
    #[test]
    fn text_in_several_pieces() {
        let document = read(
            "<MPD> <!-- c --> x <a> 1<b> 2 </b><![CDATA[]]>3 </a> <![CDATA[ &amp; ]]> z &amp;<b/>\n\
             </MPD>",
        )
        .unwrap();
        let texts: Vec<_> = document.nodes().map(Node::text).collect();
        assert_eq!(texts, ["x   &amp;  z &", "13", "2", ""]);
        // Only what has to be put together is copied.
        let copied = texts.iter().map(|text| matches!(text, Cow::Owned(_)));
        assert_eq!(copied.collect::<Vec<_>>(), [true, true, false, false]);
    }

    #[test]
    fn a_bare_ampersand_stands_for_itself() {
        let document = read("<MPD a='?a=1&b=2&'>?x=1&amp=2&y & z&</MPD>").unwrap();
        assert_eq!(document.root().attribute("a"), Some("?a=1&b=2&"));
        assert_eq!(document.root().text(), "?x=1&amp=2&y & z&");
    }

    #[test]
    fn broken_xml_is_refused_with_its_line() {
        for text in [
            "<MPD>\n<A>\n</MPD>",
            "<MPD>\n\n</mpd>",
            "<MPD>\n\n<a:B></B></MPD>",
        ] {
            assert_eq!(invalid(text).1, "an end tag does not match its start tag");
        }
        assert_eq!(
            invalid("<MPD>\n<A>\n"),
            (3, "the text ends inside an element")
        );
        assert_eq!(invalid("<MPD\n\na='1'"), (3, "the text ends inside a tag"));
        for text in [
            "<MPD a></MPD>",
            "<MPD a=1></MPD>",
            "<MPD a='1></MPD>",
            "<MPD a='1><B b='2'/></MPD>",
            "<MPD ='1'></MPD>",
            "<MPD / ></MPD>",
            "<MPD a='1' a='2'></MPD>",
            "<MPD>< a/></MPD>",
            "<MPD><!-- </MPD>",
            "<MPD><![CDATA[ </MPD>",
            "<MPD><? </MPD>",
            "<MPD><!ELEMENT a></MPD>",
            "<MPD>&unknown;</MPD>",
            "<MPD>&#0;</MPD>",
            "<MPD>&#xD800;</MPD>",
            "<MPD>&#99999999999;</MPD>",
            "<MPD>&#;</MPD>",
            "<MPD></MPD",
        ] {
            invalid(text);
        }
    }

    /// The line is that of the entity, not that of the text or the value it is
    /// in, nor the one where these end.
    #[test]
    fn an_entity_that_is_not_defined_is_named_by_its_own_line() {
        for (text, line) in [
            ("<MPD><a>&bad;\n\n\n</a></MPD>", 1),
            ("<MPD>\n<a>x\n&bad;\n\n\n<b/></a></MPD>", 3),
            ("<MPD>\n<a>&amp;\n&lt; & &amp;&bad;\n&worse;\n</a></MPD>", 3),
            ("<MPD>\n<a>x<!--\n-->\n\u{20ac}&bad;\n</a></MPD>", 4),
            ("<MPD>\n<a\nb='1\n&amp;\n&bad;\n\n'\n/></MPD>", 5),
        ] {
            assert_eq!(
                invalid(text),
                (line, "an entity that is not defined"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_text_without_the_root() {
        for text in [
            "",
            "  \n",
            "plain words",
            "words <MPD/>",
            "<html></html>",
            "<!-- only a comment -->",
            "<![CDATA[x]]><MPD/>",
        ] {
            assert!(
                matches!(read(text), Err(DashError::NotAManifest)),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_doctype_is_refused_in_any_letter_case() {
        for word in ["DOCTYPE", "doctype"] {
            let text = format!("<?xml version='1.0'?>\n<!{word} MPD [<!ENTITY a 'b'>]><MPD/>");
            assert_eq!(read(&text).err(), Some(DashError::Doctype { line: 2 }));
        }
        assert_eq!(
            read("<MPD><!DOCTYPE x></MPD>").err(),
            Some(DashError::Doctype { line: 1 })
        );
    }

    #[test]
    fn depth_costs_no_stack_whatever_the_limit() {
        let deep =
            |depth: usize| format!("<MPD>{}{}</MPD>", "<a>".repeat(depth), "</a>".repeat(depth));
        assert_eq!(
            read(&deep(100_000)).err(),
            Some(DashError::TooDeep { limit: 64 })
        );
        assert!(read(&deep(63)).is_ok());
        assert!(read(&deep(64)).is_err());

        let unlimited = Limits {
            max_depth: usize::MAX,
            ..Limits::default()
        };
        let text = deep(100_000);
        // On a stack far too small for 100 000 calls.
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(64 * 1024)
                .spawn_scoped(scope, || {
                    let document = read_with(&text, &unlimited).unwrap();
                    assert_eq!(document.nodes().count(), 100_001);
                })
                .unwrap()
                .join()
                .unwrap();
        });
    }

    #[test]
    fn attributes_are_limited_in_size_and_number() {
        let limits = Limits {
            max_attribute_bytes: 10,
            ..Limits::default()
        };
        let read = |text: &str| read_with(text, &limits).map(|_| ());
        assert_eq!(read("<MPD a='1234567890'/>"), Ok(()));
        assert_eq!(
            read("<MPD>\n<B a='12345678901'/></MPD>"),
            Err(DashError::AttributesTooLarge { line: 2 })
        );
        let many = |count: usize| {
            let list: String = (0..count).map(|index| format!(" a{index}='1'")).collect();
            format!("<MPD{list}/>")
        };
        assert_eq!(read(&many(Limits::MAX_ATTRIBUTES)), Ok(()));
        assert_eq!(
            read(&many(Limits::MAX_ATTRIBUTES + 1)),
            Err(DashError::AttributesTooLarge { line: 1 })
        );
    }

    /// Nothing that is kept of an attribute has to be looked for again: its
    /// name and its value are where the document says, to the letter.
    #[test]
    fn the_places_of_an_attribute_are_kept() {
        let text = "<MPD x:mimeType \n =  ' \u{3000}video/mp4 ' b='&#32;&lt; '/>";
        let document = read(text).unwrap();
        let [first, second] = &document.attributes[..] else {
            panic!("{document:?}");
        };
        assert_eq!(first.name(text), "mimeType");
        assert_eq!(first.name_start as usize, text.find("mimeType").unwrap());
        assert_eq!(first.value.start as usize, text.find("video").unwrap());
        assert_eq!(first.value.length as usize, "video/mp4".len());
        assert!(first.has_prefix && !first.is_replaced);
        assert_eq!(document.replaced, " < ");
        assert_eq!((second.value.start, second.value.length), (1, 1));
        assert!(!second.has_prefix && second.is_replaced);
    }

    #[test]
    fn names_and_the_space_behind_them_are_limited() {
        const MOST: usize = Limits::MAX_NAME_BYTES;
        let read = |attribute: &str| read(&format!("<MPD>\n<a\n{attribute}/></MPD>")).map(|_| ());
        let refused = |what| Err(DashError::NameTooLong { line: 3, what });
        let name = |length: usize| format!("x:{}='1'", "a".repeat(length - 2));
        assert_eq!(read(&name(MOST)), Ok(()));
        let long = read(&name(MOST + 1));
        assert_eq!(long, refused("the name of an attribute"));
        assert_eq!(
            long.unwrap_err().to_string(),
            "line 3: the name of an attribute is longer than 255 bytes"
        );
        // The space on both sides of the `=` counts together.
        let space = |before: usize, after: usize| {
            format!("a{}={}'1'", "\n".repeat(before), " ".repeat(after))
        };
        assert_eq!(read(&space(100, MOST - 100)), Ok(()));
        for (before, after) in [(MOST + 1, 0), (0, MOST + 1), (100, MOST - 99)] {
            assert_eq!(
                read(&space(before, after)),
                refused("the space around the = of an attribute")
            );
        }
    }

    #[test]
    fn elements_are_limited_in_number() {
        let limits = Limits {
            max_elements: 3,
            ..Limits::default()
        };
        let read = |text: &str| read_with(text, &limits).map(|_| ());
        assert_eq!(read("<MPD><a/><b/></MPD>"), Ok(()));
        assert_eq!(
            read("<MPD><a/><b/><c/></MPD>"),
            Err(DashError::TooManyElements { limit: 3 })
        );
    }

    #[test]
    fn attributes_are_limited_in_number_over_all_elements() {
        let limits = Limits {
            max_attributes: 4,
            ..Limits::default()
        };
        let read = |text: &str| read_with(text, &limits).map(|_| ());
        // A namespace is not kept, and so not counted.
        assert_eq!(
            read("<MPD xmlns='x' xmlns:y='z' a='1'><a a='1' b='2'/><b c='3'/></MPD>"),
            Ok(())
        );
        assert_eq!(
            read("<MPD a='1'><a a='1' b='2'/><b c='3'/><c d='4'/></MPD>"),
            Err(DashError::TooManyAttributes { limit: 4 })
        );
    }

    /// What the README says the tree takes.
    #[test]
    fn what_is_kept_is_as_small_as_the_readme_says() {
        let (element, attribute) = (size_of::<Element>(), size_of::<Attribute>());
        assert_eq!((element, attribute), (32, 16));
        let limits = Limits::default();
        let most = limits.max_elements * element + limits.max_attributes * attribute;
        assert_eq!(most, 32_000_000);
    }

    #[test]
    fn values_are_found_however_they_are_written() {
        let document = read(
            "<MPD a='1' b = \"2\" c\n=\n'3' d='&lt;' e='' f='\"' g=\"it's\" h='&#x3a;&amp;' i=' x '\
             x:a='4' é='5'>1<B/>&amp;<B/><![CDATA[2]]></MPD>",
        )
        .unwrap();
        let root = document.root();
        for (name, value) in [
            ("a", "1"),
            ("b", "2"),
            ("c", "3"),
            ("d", "<"),
            ("f", "\""),
            ("g", "it's"),
            ("h", ":&"),
            ("i", "x"),
            ("\u{e9}", "5"),
        ] {
            assert_eq!(root.attribute(name), Some(value), "{name}");
        }
        assert_eq!(root.attribute("e"), None);
        assert_eq!(root.foreign_attribute("a"), Some("4"));
        assert_eq!(root.text(), "1&2");
        assert_eq!(root.children().count(), 2);
    }
}
