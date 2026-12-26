//! A small XML reader: what a manifest uses, and nothing that could make a
//! short text large.
//!
//! The elements are kept in one flat list, linked by index. Nothing here
//! calls itself, so depth costs no stack, neither while reading nor when
//! the document is dropped. Names and values borrow from the text unless an
//! entity had to be replaced.
//!
//! A text can consist of little but the shortest elements there are, so what
//! is kept for each is kept small.

use std::borrow::Cow;
use std::num::NonZeroU32;

use crate::Limits;
use crate::error::DashError;
use crate::room::{ALLOCATION, Room};

/// The elements of a text, in the order their start tags appear. The first
/// is the root.
///
/// Every element and every attribute is kept until the manifest is made from
/// them, so [`Limits::max_elements`] and [`Limits::max_attributes`] bound how
/// much memory that takes.
#[derive(Debug, Default)]
pub(crate) struct Document<'a> {
    elements: Vec<Element<'a>>,
    attributes: Vec<Attribute<'a>>,
    /// The texts of the elements that have one.
    texts: Vec<Cow<'a, str>>,
    /// The values of the attributes that are not what they are written like.
    replaced: Values,
}

#[derive(Debug)]
struct Element<'a> {
    /// The name without its namespace prefix.
    name: &'a str,
    line: u32,
    /// Where the element's attributes are in the document's list.
    first_attribute: u32,
    attribute_count: u32,
    /// The text directly inside the element, without its children's.
    text: Place,
    /// Indexes into the document's list. The root is nobody's child, so 0
    /// says "none".
    first_child: u32,
    next_sibling: u32,
}

#[derive(Debug)]
struct Attribute<'a> {
    /// From the first letter of its name to the quote that ends its value.
    written: &'a str,
    /// How long the name is, its namespace prefix included.
    name_length: u32,
    /// Where its value is, if entities were replaced in it.
    replaced: Place,
}

impl<'a> Attribute<'a> {
    fn name(&self) -> (Option<&'a str>, &'a str) {
        split_name(&self.written[..self.name_length as usize])
    }

    /// The value between its quotes, before entities are replaced.
    fn raw(&self) -> &'a str {
        // `name = "value"`: the space around the `=` holds no quote.
        let rest = &self.written[self.name_length as usize..];
        let open = rest.find(['"', '\'']).map_or(rest.len(), |at| at + 1);
        rest.get(open..rest.len() - 1).unwrap_or("")
    }
}

/// A place in one of the document's lists, or none.
#[derive(Debug, Clone, Copy, Default)]
struct Place(Option<NonZeroU32>);

impl Place {
    /// The place of the last entry of a list with `length` entries.
    fn last_of(length: usize) -> Option<Self> {
        let place = NonZeroU32::new(u32::try_from(length).ok()?)?;
        Some(Self(Some(place)))
    }

    fn index(self) -> Option<usize> {
        self.0.map(|place| place.get() as usize - 1)
    }
}

/// Many short texts in one piece of memory.
#[derive(Debug, Default)]
struct Values {
    text: String,
    /// Where each ends, and the next one begins.
    ends: Vec<usize>,
}

impl Values {
    fn get(&self, index: usize) -> &str {
        let start = index.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.text[start..self.ends[index]]
    }
}

impl<'a> Document<'a> {
    pub(crate) fn root(&self) -> Node<'_, 'a> {
        Node {
            document: self,
            index: 0,
        }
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
    fn element(self) -> &'d Element<'a> {
        &self.document.elements[self.index]
    }

    pub(crate) fn is(self, name: &str) -> bool {
        self.element().name == name
    }

    /// The line the start tag begins on.
    pub(crate) fn line(self) -> usize {
        self.element().line as usize
    }

    fn attributes(self) -> &'d [Attribute<'a>] {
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
        let attribute = self.attributes().iter().find(|attribute| {
            let (prefix, local) = attribute.name();
            local == name && prefix.is_some() == prefixed
        })?;
        let value = match attribute.replaced.index() {
            Some(index) => self.document.replaced.get(index),
            None => attribute.raw(),
        };
        Some(value.trim()).filter(|value| !value.is_empty())
    }

    /// The text directly inside the element, without spaces around it.
    pub(crate) fn text(self) -> &'d str {
        let index = self.element().text.index();
        index.map_or("", |index| self.document.texts[index].trim())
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
/// manifest with this text: what is copied out of the text is counted there.
pub(crate) fn read<'a>(
    text: &'a str,
    root: &str,
    room: &mut Room<'_>,
) -> Result<Document<'a>, DashError> {
    Reader {
        text,
        position: text.len() - text.trim_start_matches('\u{feff}').len(),
        line: 1,
        counted_to: 0,
        limits: room.limits,
        room,
        document: Document::default(),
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
            self.add_text(&rest[..before], true)?;
            self.position += before;

            let rest = &rest[before..];
            if rest.starts_with("<!--") {
                self.skip_past(4, "-->", "a comment does not end")?;
            } else if rest.starts_with("<![CDATA[") {
                let inside = self.skip_past(9, "]]>", "a CDATA section does not end")?;
                self.add_text(inside, false)?;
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

    /// Adds text to the innermost open element.
    fn add_text(&mut self, raw: &'a str, entities: bool) -> Result<(), DashError> {
        let blank = raw.trim_ascii().is_empty();
        let Some(open) = self.open.last() else {
            // Nothing but space may come before the root.
            return if blank {
                Ok(())
            } else {
                Err(DashError::NotAManifest)
            };
        };
        let index = open.index;
        let text = self.document.elements[index].text.index();
        // The space between child elements is not worth keeping.
        if raw.is_empty() || (blank && text.is_none()) {
            return Ok(());
        }
        let text = match text {
            Some(text) => text,
            None => {
                let texts = &mut self.document.texts;
                texts.push(Cow::Borrowed(""));
                let place = Place::last_of(texts.len()).ok_or(TOO_MANY_ELEMENTS)?;
                self.document.elements[index].text = place;
                self.document.texts.len() - 1
            }
        };
        let text = &mut self.document.texts[text];
        let has_entities = entities && raw.contains('&');
        if text.is_empty() && !has_entities {
            *text = Cow::Borrowed(raw);
            return Ok(());
        }
        // From here on it is a copy: what it was so far, and this. There may
        // be one for every element, so the least a copy takes counts as well.
        if let Cow::Borrowed(before) = text {
            self.room.take(ALLOCATION)?;
            self.room.grown(before.len())?;
        }
        self.room.grown(raw.len())?;
        if !has_entities {
            text.to_mut().push_str(raw);
        } else if !replace_entities(raw, text.to_mut()) {
            return Err(self.invalid(UNDEFINED));
        }
        Ok(())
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
        let index_kept = u32::try_from(index).map_err(|_| TOO_MANY_ELEMENTS)?;
        let first_attribute = self.document.attributes.len();
        let first_kept = u32::try_from(first_attribute).map_err(|_| TOO_MANY_ATTRIBUTES)?;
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
            name: local,
            // Only ever shown to somebody.
            line: u32::try_from(line).unwrap_or(u32::MAX),
            first_attribute: first_kept,
            // No more than `Limits::MAX_ATTRIBUTES`.
            attribute_count: (self.document.attributes.len() - first_attribute) as u32,
            text: Place::default(),
            first_child: 0,
            next_sibling: 0,
        });
        if let Some(parent) = self.open.last_mut() {
            if parent.last_child == 0 {
                self.document.elements[parent.index].first_child = index_kept;
            } else {
                self.document.elements[parent.last_child].next_sibling = index_kept;
            }
            parent.last_child = index;
        }
        if !ended {
            self.open.push(Open {
                index,
                name,
                last_child: 0,
            });
        }
        Ok(())
    }

    /// Reads one `name="value"`. `first` is where the attributes of this
    /// element begin, `line` where its tag does.
    fn attribute(&mut self, first: usize, line: usize) -> Result<(), DashError> {
        let from = self.position;
        let name = self.name();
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
        let twice = |other: &Attribute<'_>| other.name() == (None, local);
        if prefix.is_none() && self.document.attributes[first..].iter().any(twice) {
            return Err(self.invalid("an attribute is written twice"));
        }
        let name_length =
            u32::try_from(name.len()).map_err(|_| DashError::AttributesTooLarge { line })?;
        let mut replaced = Place::default();
        if raw.contains('&') {
            self.room.grown(raw.len())?;
            let values = &mut self.document.replaced;
            if !replace_entities(raw, &mut values.text) {
                return Err(self.invalid(UNDEFINED));
            }
            values.ends.push(values.text.len());
            replaced = Place::last_of(values.ends.len()).ok_or(TOO_MANY_ATTRIBUTES)?;
        }
        self.document.attributes.push(Attribute {
            written: &self.text[from..self.position],
            name_length,
            replaced,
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

const UNDEFINED: &str = "an entity that is not defined";

/// More of something than the document's lists can count, which only a caller
/// who raised the [`Limits`] and has gigabytes of text can reach.
const TOO_MANY_ELEMENTS: DashError = DashError::TooManyElements {
    limit: u32::MAX as usize,
};
const TOO_MANY_ATTRIBUTES: DashError = DashError::TooManyAttributes {
    limit: u32::MAX as usize,
};

/// Adds `raw` to `text` with the five named entities and numeric references
/// replaced, once: what comes out is not looked at again, and is never longer
/// than what went in. False when there is an entity that is not defined.
///
/// An `&` that begins no entity stands for itself. Links are often written
/// with a bare `&`, and there is only one thing it can mean.
fn replace_entities(raw: &str, text: &mut String) -> bool {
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
            return false;
        };
        text.push(character);
        rest = &rest[name.len() + 1..];
    }
    text.push_str(rest);
    true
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
    #[cfg(target_pointer_width = "64")]
    fn what_is_kept_is_as_small_as_the_readme_says() {
        let element = size_of::<Element<'_>>();
        let with_text = element + size_of::<Cow<'_, str>>();
        let attribute = size_of::<Attribute<'_>>();
        let replaced = attribute + size_of::<usize>();
        assert_eq!((element, with_text), (40, 64));
        assert_eq!((attribute, replaced), (24, 32));
        let limits = Limits::default();
        let most = limits.max_elements * with_text + limits.max_attributes * replaced;
        assert_eq!(most, 64_000_000);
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
