//! Reading TTML, which is also called DFXP: a file of its own, or the
//! document in a sample of an MP4 file.

use std::collections::HashMap;

use crate::error::{At, Error, ErrorKind};
use crate::model::{Look, Style, TextBuilder};
use crate::scan::{References, decode, digits, take};
use crate::sink::{Found, LATEST, Sink};
use crate::xml::{Around, Attributes, Tag, Token, Tokens, local};

/// What a document is part of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Within {
    /// Nothing: a cue without an end cannot be shown.
    File,
    /// The sample of an MP4 file that begins at this byte. The sample has a
    /// time, which stands in for one that the document leaves out.
    Sample(usize),
}

/// Times inside a document are kept in millionths of a second. Frames and
/// ticks are not whole milliseconds, and they are added up.
type Micros = i64;

/// Reads a document. Times in the cues count from where the document does.
pub(crate) fn read(text: &str, within: Within, sink: &mut Sink) -> Result<(), Error> {
    let mut tokens = Tokens::new(text);
    let mut reader = Reader {
        within,
        clock: Clock::default(),
        styles: HashMap::new(),
        open: Vec::new(),
        cues: Vec::new(),
        prefix: "",
        in_stray_words: false,
        has_lost_begin: false,
        has_lost_end: false,
        has_aside_words: false,
        has_root_ended: false,
        line: 1,
        sink,
    };
    let mut seen_root = false;
    loop {
        tokens.around = reader.around();
        let Some(token) = tokens.next() else {
            break;
        };
        reader.line = tokens.line();
        if !matches!(token, Token::Start(_) | Token::End { is_clean: true, .. }) {
            reader.look_for_lost_times(tokens.written());
        }
        match token {
            Token::Start(tag) if !seen_root => {
                if local(tag.name) != "tt" {
                    break;
                }
                seen_root = true;
                reader.clock = Clock::of(&tag);
                reader.prefix = prefix_of(tag.name);
                reader.start(&tag)?;
            }
            Token::Start(tag) => reader.start(&tag)?,
            Token::End { name, is_clean } => reader.end(name, is_clean)?,
            Token::Text(words) => reader.words(words, true)?,
            Token::Data(words) => reader.words(words, false)?,
            Token::Broken => reader.lose_words_of_cue(),
        }
        if seen_root && reader.open.is_empty() {
            break;
        }
    }
    if reader.has_root_ended {
        reader.close_to(0)?;
    }
    // What is still open was cut off, so it is not known what it said.
    while let Some(cue) = reader.cues.pop() {
        reader.sink.leave_out(cue.at);
    }
    let at = reader.at();
    sink.step(tokens.looked_at);
    if !seen_root {
        return Err(sink.error(at, ErrorKind::NotTtml));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `p`: a cue.
    Paragraph,
    /// `span` and the elements around a cue.
    Known,
    /// One that TTML does not have, under the prefix of the document's own: a
    /// name that is misspelt or damaged. What is in it is read all the same.
    Unknown,
    /// One with another prefix. The text in it is not for the screen.
    Foreign,
    /// Metadata, layout and animation. Nothing in it is for the screen.
    Aside,
}

impl Kind {
    fn of(tag: &Tag<'_>, prefix: &str) -> Self {
        // `div:region` was `div region`. What is in it are cues, and not a
        // region.
        let own = prefix_of(tag.name);
        let was = local(own.strip_suffix(':').unwrap_or(own));
        if own != prefix && matches!(was, "body" | "div" | "p" | "span") {
            return Self::Foreign;
        }
        match local(tag.name) {
            "p" => Self::Paragraph,
            "tt" | "head" | "styling" | "body" | "div" | "span" => Self::Known,
            "metadata" | "title" | "desc" | "copyright" | "agent" | "name" | "actor" | "layout"
            | "region" | "style" | "initial" | "set" | "animate" | "animation" | "resources"
            | "image" | "audio" | "data" | "source" | "chunk" | "profile" | "features"
            | "feature" | "extensions" | "extension" => Self::Aside,
            _ if prefix_of(tag.name) == prefix => Self::Unknown,
            _ => Self::Foreign,
        }
    }

    /// Whether words in it are for the screen.
    fn is_shown(self) -> bool {
        !matches!(self, Self::Foreign | Self::Aside)
    }
}

/// The prefix of a name, with its colon.
fn prefix_of(name: &str) -> &str {
    &name[..name.len() - local(name).len()]
}

/// An element that has not ended yet.
#[derive(Debug)]
struct Open<'a> {
    name: &'a str,
    kind: Kind,
    /// When it begins, and none if neither it nor an element around it says.
    begin: Option<Micros>,
    end: Option<Micros>,
    /// Whether the end is its own, and not that of an element around it.
    has_own_end: bool,
    /// Whether a time on it or around it cannot be read.
    is_damaged: bool,
    /// Whether its children come one after the other and not all at once.
    in_sequence: bool,
    /// With `in_sequence`, when the last child ended.
    reached: Micros,
    keeps_space: bool,
    /// Whether it is metadata, and names without a prefix are not TTML's in it.
    is_renamed: bool,
    look: Look,
    /// Whether it has a cue of its own.
    has_cue: bool,
}

/// A cue whose words are being read.
#[derive(Debug)]
struct Cue {
    at: At,
    is_paragraph: bool,
    begin: Option<Micros>,
    end: Option<Micros>,
    is_damaged: bool,
    /// Whether its paragraph says when it ends. Times inside it are then
    /// those of single words, for karaoke, and the cue stays whole.
    is_timed: bool,
    text: TextBuilder,
    length: usize,
    /// Whether the last character was a space that stands for many.
    after_space: bool,
    /// Whether it had words that could not be told from markup, or from words
    /// that are not for the screen.
    has_lost_words: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct StyleChange {
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
}

impl StyleChange {
    fn or(self, other: Self) -> Self {
        Self {
            bold: self.bold.or(other.bold),
            italic: self.italic.or(other.italic),
            underline: self.underline.or(other.underline),
        }
    }

    fn apply(self, style: Style) -> Style {
        Style {
            bold: self.bold.unwrap_or(style.bold),
            italic: self.italic.unwrap_or(style.italic),
            underline: self.underline.unwrap_or(style.underline),
        }
    }
}

/// The attributes that matter, of any element.
#[derive(Debug, Default)]
struct Wanted<'a> {
    begin: Option<&'a str>,
    end: Option<&'a str>,
    duration: Option<&'a str>,
    container: Option<&'a str>,
    space: Option<&'a str>,
    id: Option<&'a str>,
    /// Whether names without a prefix are somebody else's from here on.
    is_renamed: bool,
    /// Those the element names, and over them those it writes itself.
    style: StyleChange,
}

impl Wanted<'_> {
    fn is_timed(&self) -> bool {
        self.begin.or(self.end).or(self.duration).is_some()
    }
}

struct Reader<'a, 's> {
    within: Within,
    clock: Clock,
    styles: HashMap<&'a str, StyleChange>,
    open: Vec<Open<'a>>,
    cues: Vec<Cue>,
    /// What stands in front of the names that are TTML's.
    prefix: &'a str,
    /// Whether words in no cue were counted since the last paragraph.
    in_stray_words: bool,
    /// Whether something in no cue, since the last paragraph, says when it
    /// begins. It was the tag of a paragraph, and is none any more.
    has_lost_begin: bool,
    /// The same for when it ends.
    has_lost_end: bool,
    /// Whether the last element that is not for the screen had words.
    has_aside_words: bool,
    /// Whether the last tag was the end of the root, though others were open.
    has_root_ended: bool,
    line: usize,
    sink: &'s mut Sink,
}

impl<'a> Reader<'a, '_> {
    fn at(&self) -> At {
        match self.within {
            Within::File => At::Line(self.line),
            Within::Sample(byte) => At::Byte(byte),
        }
    }

    fn around(&self) -> Around {
        match self.cues.last() {
            None => Around::NoCue,
            Some(cue) if cue.is_paragraph => Around::Paragraph,
            Some(_) => Around::Span,
        }
    }

    fn wanted(&self, tag: &Tag<'a>) -> Wanted<'a> {
        let mut wanted = Wanted::default();
        let mut written = StyleChange::default();
        for (name, value) in tag.attributes() {
            match local(name) {
                "xmlns" => wanted.is_renamed = !value.contains("/ttml") && !value.contains("/ttaf"),
                "begin" => wanted.begin = Some(value),
                "end" => wanted.end = Some(value),
                "dur" => wanted.duration = Some(value),
                "timeContainer" => wanted.container = Some(value),
                "space" => wanted.space = Some(value),
                "id" => wanted.id = Some(value),
                "fontWeight" => written.bold = Some(value.trim() == "bold"),
                "fontStyle" => {
                    written.italic = Some(matches!(value.trim(), "italic" | "oblique"));
                }
                "textDecoration" => {
                    let mut words = value.split_ascii_whitespace();
                    written.underline = Some(words.any(|word| word == "underline"));
                }
                // The last one named counts most.
                "style" => {
                    for id in value.split_ascii_whitespace() {
                        if let Some(style) = self.styles.get(id) {
                            wanted.style = style.or(wanted.style);
                        }
                    }
                }
                _ => {}
            }
        }
        wanted.style = written.or(wanted.style);
        wanted
    }

    /// The element that is open though its end must be missing, if the tag is
    /// one of TTML's that are never inside it.
    fn without_end(&self, tag: &Tag<'a>, wanted: &Wanted<'_>) -> Option<usize> {
        let parent = self.open.last()?;
        let name = local(tag.name);
        let is_own = prefix_of(tag.name) == self.prefix;
        // Names with the prefix of the document's own stay TTML's.
        let is_renamed = self.prefix.is_empty() && (parent.is_renamed || wanted.is_renamed);
        match parent.kind {
            // Metadata and animation have none of these in them. Only the head
            // is left alone, because there are no cues in it.
            Kind::Aside => {
                let is_wanted = matches!(name, "body" | "div" | "p" | "span")
                    && (wanted.is_timed() || (is_own && !is_renamed));
                let part = self
                    .open
                    .iter()
                    .rfind(|open| matches!(local(open.name), "head" | "body"));
                let is_in_head = part.is_some_and(|open| local(open.name) == "head");
                (is_wanted && !is_in_head)
                    .then(|| self.open.iter().position(|open| open.kind == Kind::Aside))?
            }
            // A span that is a cue, in a paragraph full of them.
            Kind::Foreign if name == "span" && is_own && wanted.is_timed() => {
                let cue = self.open.iter().rposition(|open| open.has_cue)?;
                let mut inside = self.open[cue..].iter();
                let first = inside.position(|open| open.kind == Kind::Foreign)?;
                Some(cue + first)
            }
            _ => None,
        }
    }

    fn start(&mut self, tag: &Tag<'a>) -> Result<(), Error> {
        self.has_root_ended = false;
        let at = self.at();
        let name = local(tag.name);
        let wanted = self.wanted(tag);
        if let Some(index) = self.without_end(tag, &wanted) {
            // Words of the cue may have been behind the end that is missing.
            if self.open[index].kind == Kind::Aside && self.has_aside_words {
                self.lose_words_of_cue();
            }
            self.close_to(index)?;
        }
        let parent_kind = self.open.last().map_or(Kind::Known, |parent| parent.kind);
        let kind = match (parent_kind, Kind::of(tag, self.prefix)) {
            (Kind::Aside, _) => Kind::Aside,
            // The tag around it may be all that is left of the cue before.
            (_, Kind::Paragraph) => Kind::Paragraph,
            // There is one root. This is what is left of `tt:p`.
            (_, Kind::Known) if name == "tt" && !self.open.is_empty() => Kind::Unknown,
            (Kind::Foreign, Kind::Known | Kind::Unknown) if !self.cues.is_empty() => Kind::Foreign,
            (_, kind) => kind,
        };
        if tag.is_broken {
            // Without its `>`, a `<p>` has the words in its name.
            let own = tag.name.strip_prefix(self.prefix).unwrap_or_default();
            if matches!(kind, Kind::Unknown | Kind::Foreign) && own.starts_with('p') {
                self.lose_words();
            } else {
                self.lose_words_of_cue();
            }
        }
        if name == "br" {
            if let Some(cue) = self.cues.last_mut().filter(|_| parent_kind.is_shown()) {
                cue.text.push('\n', &Look::default());
            }
            // Nothing is ever in it, so a missing end tag does no harm.
            return Ok(());
        }
        if kind == Kind::Aside && parent_kind != Kind::Aside {
            self.has_aside_words = false;
        }
        // A paragraph has none inside it, so the end of the last is missing.
        if kind == Kind::Paragraph
            && let Some(last) = self.open.iter().position(|open| open.kind == kind)
        {
            self.close_to(last)?;
        }
        if kind == Kind::Paragraph {
            self.forget_lost();
        }

        if name == "style"
            && let Some(id) = wanted.id
        {
            /// An entry of the table, with the room it leaves free.
            const STYLE: usize = 64;
            self.sink.take(STYLE, at)?;
            self.styles.insert(id, wanted.style);
        }
        let mut element = self.timed(tag, kind, &wanted);
        // Inside a span that is a cue, one that begins when that is over could
        // never be seen. So it is the next, and the end of the last is missing.
        if wanted.is_timed()
            && let Some(last) = self.open.iter().rposition(|open| open.has_cue)
            && self.open[last].kind != Kind::Paragraph
            && self.open[last]
                .end
                .is_some_and(|end| element.begin >= Some(end))
        {
            self.close_to(last)?;
            element = self.timed(tag, kind, &wanted);
        }
        // The same is true of a part of the document inside another.
        if wanted.is_timed()
            && name == "div"
            && let Some(last) = self
                .open
                .iter()
                .rposition(|open| local(open.name) == name && open.has_own_end)
            && self.open[last]
                .end
                .is_some_and(|end| element.begin >= Some(end))
        {
            self.close_to(last)?;
            element = self.timed(tag, kind, &wanted);
        }
        element.has_cue = kind == Kind::Paragraph
            || ((name == "span" || kind == Kind::Unknown)
                && kind.is_shown()
                && wanted.is_timed()
                && match self.cues.last() {
                    Some(cue) => !cue.is_timed,
                    None => name == "span" && !self.is_in_lost_cue(),
                });
        // The times of a span count from those of its paragraph. And a name that
        // nobody knows, in a broken tag, has the rest of that tag behind it.
        let has_lost_base = match self.cues.last() {
            Some(cue) => kind == Kind::Unknown && cue.is_damaged,
            None => self.has_lost_begin,
        };

        // The name may have taken words with it.
        if kind == Kind::Unknown && !element.has_cue {
            self.lose_words_of_cue();
        }
        if tag.is_empty {
            self.pass(&element);
            return Ok(());
        }
        let limit = self.sink.limits.max_depth;
        if self.open.len() >= limit {
            return Err(self.sink.error(at, ErrorKind::TooDeep { limit }));
        }
        if element.has_cue {
            self.cues.push(Cue {
                at,
                is_paragraph: kind == Kind::Paragraph,
                begin: element.begin,
                end: element.end,
                // The stray byte may have been in the name of a time, and so
                // may what is lost of a broken tag.
                is_damaged: element.is_damaged
                    || tag.is_broken
                    || tag.has_stray_byte()
                    || has_lost_base,
                is_timed: wanted.end.or(wanted.duration).is_some(),
                text: TextBuilder::default(),
                length: 0,
                after_space: false,
                has_lost_words: tag.is_broken,
            });
        }
        self.open.push(element);
        Ok(())
    }

    /// Looks for times in what is no tag. In a cue they are words, or damage
    /// of its own.
    fn look_for_lost_times(&mut self, written: &str) {
        if !self.cues.is_empty() {
            return;
        }
        self.sink.step(written.len());
        for (name, _) in Attributes::of(written) {
            match local(name) {
                "begin" => self.has_lost_begin = true,
                "end" | "dur" => self.has_lost_end = true,
                _ => {}
            }
        }
    }

    /// Whether what is next, in no cue, is part of a paragraph that says when
    /// it ends but has lost its name. The times in one like that are those of
    /// single words.
    fn is_in_lost_cue(&self) -> bool {
        let mut open = self.open.iter();
        self.has_lost_end || open.any(|open| open.kind != Kind::Known && open.has_own_end)
    }

    /// A paragraph begins or ends. What was lost before is no part of the next.
    fn forget_lost(&mut self) {
        self.in_stray_words = false;
        self.has_lost_begin = false;
        self.has_lost_end = false;
    }

    /// An element with its times worked out from those around it.
    fn timed(&self, tag: &Tag<'a>, kind: Kind, wanted: &Wanted<'_>) -> Open<'a> {
        let parent = self.open.last();
        let in_sequence = parent.is_some_and(|parent| parent.in_sequence);
        let base = match parent {
            Some(parent) if parent.in_sequence => parent.reached,
            Some(parent) => parent.begin.unwrap_or(0),
            None => 0,
        };
        // A name that nobody knows is damage enough. The times of a broken tag
        // like that are in the next one, or were never there.
        // And when a broken tag around cues had no times, those of the cues are
        // right without it.
        let has_lost_times = kind != Kind::Unknown && tag.has_lost_times();
        let mut is_damaged = has_lost_times || parent.is_some_and(|parent| parent.is_damaged);
        let mut time = |written: Option<&str>| {
            let time = self.clock.time(written?);
            is_damaged |= time.is_none();
            time
        };
        let begin = match time(wanted.begin) {
            Some(offset) => Some(base.saturating_add(offset)),
            None if in_sequence => Some(base),
            None => parent.and_then(|parent| parent.begin),
        };
        let ends = [
            parent.and_then(|parent| parent.end),
            time(wanted.end).map(|end| base.saturating_add(end)),
            time(wanted.duration).map(|length| begin.unwrap_or(base).saturating_add(length)),
        ];
        let look = parent.map(|parent| parent.look.clone()).unwrap_or_default();
        Open {
            name: tag.name,
            kind,
            begin,
            end: ends.into_iter().flatten().min(),
            has_own_end: wanted.end.or(wanted.duration).is_some(),
            is_damaged,
            in_sequence: wanted.container.map(str::trim) == Some("seq"),
            reached: begin.unwrap_or(0),
            keeps_space: match wanted.space.map(str::trim) {
                Some("preserve") => true,
                Some("default") => false,
                _ => parent.is_some_and(|parent| parent.keeps_space),
            },
            is_renamed: parent.is_some_and(|parent| parent.is_renamed)
                || (kind == Kind::Aside && wanted.is_renamed),
            look: Look {
                style: wanted.style.apply(look.style),
                ..look
            },
            has_cue: false,
        }
    }

    /// Tells the element around it when this one has ended.
    fn pass(&mut self, element: &Open<'_>) {
        if let Some(parent) = self.open.last_mut()
            && parent.in_sequence
        {
            parent.reached = element.end.or(element.begin).unwrap_or(parent.reached);
        }
    }

    fn end(&mut self, name: &str, is_clean: bool) -> Result<(), Error> {
        // One whose children have not ended ends them too. But the root has all
        // cues in it, and `</tt>` may be what is left of `</ttm:title>`. So it
        // goes on, unless this was the last tag.
        let mut index = self.open.iter().rposition(|open| open.name == name);
        let is_early = index == Some(0) && self.open.len() > 1;
        if is_early {
            index = None;
        }
        self.has_root_ended = is_early && is_clean;
        if index.is_none() && local(name) != "br" {
            self.lose_words_of_cue();
            // One of the two tags is damaged when they do not fit each other.
            // An element that nobody knows, or a span that is a cue, would go
            // on to the end of what it is in, and take all cues until there
            // with it. It is not looked for outside of the paragraph this is
            // in.
            index = self
                .open
                .iter()
                .rposition(|open| open.kind != Kind::Known || open.has_cue)
                .filter(|index| self.open[*index].kind != Kind::Paragraph);
        }
        if let Some(index) = index {
            self.close_to(index)?;
        }
        // Without its `>` the tag goes on to the next one. What is behind the
        // name are then words of the cue around the element that has ended.
        if !is_clean {
            self.lose_words_of_cue();
        }
        if local(name) == "p" {
            self.forget_lost();
        }
        Ok(())
    }

    /// Ends all open elements down to this one.
    fn close_to(&mut self, index: usize) -> Result<(), Error> {
        while self.open.len() > index {
            let Some(element) = self.open.pop() else {
                break;
            };
            self.pass(&element);
            // Its own end is missing, so it is not known where the words for
            // the screen went on.
            let is_outermost = self.open.last().is_none_or(|open| open.kind != Kind::Aside);
            if element.kind == Kind::Aside
                && is_outermost
                && self.open.len() > index
                && self.has_aside_words
            {
                self.lose_words();
            }
            if element.has_cue
                && let Some(cue) = self.cues.pop()
            {
                self.finish(cue)?;
            }
        }
        Ok(())
    }

    fn finish(&mut self, cue: Cue) -> Result<(), Error> {
        let text = cue.text.finish();
        if text.is_empty() {
            if cue.has_lost_words {
                self.leave_out(cue.at);
            }
            return Ok(());
        }
        let millis = |time: Micros| time.saturating_add(500) / 1000;
        let (start, end) = (cue.begin.map(millis), cue.end.map(millis));
        let (start, is_known) = match self.within {
            Within::File => (Some(start.unwrap_or(0)), end.is_some()),
            Within::Sample(_) => (start, true),
        };
        if cue.is_damaged || !is_known {
            self.leave_out(cue.at);
            return Ok(());
        }
        #[cfg(test)]
        if cue.has_lost_words {
            self.sink.lost_words.push(cue.at);
        }
        self.sink.add(Found { start, end, text }, cue.at)
    }

    /// Counts a cue that has ended. What was lost inside of it is then no loss
    /// of the paragraph around it as well.
    fn leave_out(&mut self, at: At) {
        self.sink.leave_out(at);
        if let Some(around) = self.cues.last_mut() {
            around.has_lost_words = false;
        }
    }

    /// The cue that is being read may have had words where something is damaged.
    fn lose_words_of_cue(&mut self) {
        if let Some(cue) = self.cues.last_mut() {
            cue.has_lost_words = true;
        }
    }

    /// Words that are not on the screen, though they may have been meant to be.
    /// The cue they are in counts as left out if it has no others. In no cue
    /// they are what is left of one, and count once.
    fn lose_words(&mut self) {
        if let Some(cue) = self.cues.last_mut() {
            cue.has_lost_words = true;
            return;
        }
        let around = self.open.get(1).map(|open| local(open.name));
        if !self.in_stray_words && around.is_some_and(|name| name != "head") {
            self.in_stray_words = true;
            self.sink.leave_out(self.at());
        }
    }

    fn words(&mut self, words: &str, has_entities: bool) -> Result<(), Error> {
        let Some(element) = self.open.last() else {
            return Ok(());
        };
        let kind = element.kind;
        let Some(cue) = self.cues.last_mut().filter(|_| kind.is_shown()) else {
            // What a damaged tag leaves between two cues is no word.
            let is_word = |c: char| !c.is_whitespace() && !matches!(c, '<' | '>' | '\u{fffd}');
            let word = words.find(is_word);
            self.sink.step(word.unwrap_or(words.len()));
            if word.is_some() {
                if kind == Kind::Aside {
                    self.has_aside_words = true;
                } else {
                    self.lose_words();
                }
            }
            return Ok(());
        };
        cue.length += words.len();
        self.sink.check_length(cue.length, cue.at)?;
        self.sink.step(words.len());
        let mut push = |part: &str| {
            if element.keeps_space {
                cue.after_space = false;
                cue.text.push_str(part, &element.look);
                return;
            }
            for character in part.chars() {
                let is_space = matches!(character, ' ' | '\t' | '\n' | '\r');
                if !is_space {
                    cue.text.push(character, &element.look);
                } else if !cue.after_space {
                    cue.text.push(' ', &element.look);
                }
                cue.after_space = is_space;
            }
        };
        if has_entities {
            decode(words, References::Whole, push);
        } else {
            push(words);
        }
        Ok(())
    }
}

/// What a second is made of, as the root element says.
#[derive(Debug, Clone, Copy)]
struct Clock {
    /// How long a frame is, in seconds, as a fraction.
    frame: (u64, u64),
    sub_frames: u64,
    tick: (u64, u64),
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            frame: (1, 30),
            sub_frames: 1,
            tick: (1, 1),
        }
    }
}

impl Clock {
    fn of(root: &Tag<'_>) -> Self {
        let number = |text: &str| {
            let number: u32 = text.trim().parse().ok()?;
            (number > 0).then_some(u64::from(number))
        };
        let mut rate = None;
        let mut multiplier = (1, 1);
        let mut sub_frames = 1;
        let mut ticks = None;
        for (name, value) in root.attributes() {
            match local(name) {
                "frameRate" => rate = number(value),
                // Written with a space, and with a colon in older documents.
                "frameRateMultiplier" => {
                    let mut parts = value.trim().splitn(2, [' ', ':']).map(number);
                    if let (Some(Some(over)), Some(Some(under))) = (parts.next(), parts.next()) {
                        multiplier = (over, under);
                    }
                }
                "subFrameRate" => sub_frames = number(value).unwrap_or(1),
                "tickRate" => ticks = number(value),
                _ => {}
            }
        }
        let (over, under) = multiplier;
        let frame = (under, rate.unwrap_or(30) * over);
        Self {
            frame,
            sub_frames,
            tick: match (ticks, rate) {
                (Some(ticks), _) => (1, ticks),
                (None, Some(_)) => (frame.0, frame.1.saturating_mul(sub_frames)),
                (None, None) => (1, 1),
            },
        }
    }

    /// Reads `00:00:01.5`, `00:00:01:12`, `1.5s`, `36f` and the like.
    fn time(&self, written: &str) -> Option<Micros> {
        let mut rest = written.trim();
        let first: u64 = digits(&mut rest)?.parse().ok()?;
        let time = if rest.starts_with(':') {
            let two = |rest: &mut &str, most: u64| {
                let number: u64 = digits(rest)?.parse().ok()?;
                (number <= most).then_some(number)
            };
            take(&mut rest, ':');
            let minutes = two(&mut rest, 59)?;
            if !take(&mut rest, ':') {
                return None;
            }
            // 60 is for a leap second.
            let seconds = two(&mut rest, 60)?;
            let whole = first
                .checked_mul(3600)?
                .checked_add(minutes * 60 + seconds)?;
            let mut time = scale(whole, 0, (1, 1))?;
            if take(&mut rest, ':') {
                let frames = digits(&mut rest)?.parse().ok()?;
                time = time.checked_add(scale(frames, 0, self.frame)?)?;
                if take(&mut rest, '.') {
                    let parts = digits(&mut rest)?.parse().ok()?;
                    let (over, under) = self.frame;
                    let part = (over, under.saturating_mul(self.sub_frames));
                    time = time.checked_add(scale(parts, 0, part)?)?;
                }
            } else {
                time = time.checked_add(scale(0, fraction(&mut rest)?, (1, 1))?)?;
            }
            time
        } else {
            let part = fraction(&mut rest)?;
            let unit = match std::mem::take(&mut rest) {
                "h" => (3600, 1),
                "m" => (60, 1),
                // Without a unit it is against the rules, and means seconds.
                "s" | "" => (1, 1),
                "ms" => (1, 1000),
                "f" => self.frame,
                "t" => self.tick,
                _ => return None,
            };
            scale(first, part, unit)?
        };
        (rest.is_empty() && time <= LATEST * 1000).then_some(time)
    }
}

/// The millionths behind a point, or 0 without one.
fn fraction(rest: &mut &str) -> Option<u64> {
    if !take(rest, '.') && !take(rest, ',') {
        return Some(0);
    }
    let digits = digits(rest)?;
    (0..6).try_fold(0, |part, place| {
        let digit = digits.as_bytes().get(place).map_or(0, |digit| digit - b'0');
        Some(part * 10 + u64::from(digit))
    })
}

/// `whole` units and so many millionths of one, where a unit is this fraction
/// of a second.
fn scale(whole: u64, millionths: u64, (over, under): (u64, u64)) -> Option<Micros> {
    let count = u128::from(whole) * 1_000_000 + u128::from(millionths);
    let micros = count.checked_mul(u128::from(over))? / u128::from(under);
    Micros::try_from(micros).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::sink::Limits;

    fn clock(attributes: &str) -> Clock {
        let text = format!("<tt {attributes}>");
        match Tokens::new(&text).next() {
            Some(Token::Start(tag)) => Clock::of(&tag),
            other => panic!("{other:?}"),
        }
    }

    /// What a cue says, by its number.
    type CueOf = fn(usize) -> String;

    /// Reads a hundred cues, of which the one with the number 40 is this one.
    /// Gives the numbers of the lines that were read, those of the cues that
    /// may have lost words, and how many were left out, with the first.
    fn hundred(cue: CueOf, damaged: &str) -> (Vec<usize>, Vec<At>, Option<At>) {
        let mut text = "<tt><body><div>\n".to_owned();
        for number in 0..100 {
            let (begin, end) = (number + 10, number + 11);
            let inside = match number {
                40 => damaged.to_owned(),
                _ => cue(number),
            };
            text += &format!("<p begin='{begin}s' end='{end}s'>{inside}</p>\n");
        }
        text += "</div></body></tt>";
        let mut sink = Sink::new(&Limits::default());
        read(&text, Within::File, &mut sink).unwrap();
        let numbers = sink.found.iter().map(|cue| {
            let number = usize::try_from(cue.start.unwrap() / 1000).unwrap() - 10;
            assert!(number == 40 || cue.text.words() == format!("line {number}"));
            number
        });
        let numbers = numbers.collect();
        assert!(sink.tally.left_out <= 1);
        let left_out = sink.tally.first_left_out.map(|place| place.at);
        (numbers, sink.lost_words, left_out)
    }

    const OPENINGS: [&str; 4] = ["<!--", "<![CDATA[", "<?x", "<!x"];

    /// The other 99 are there, and the one is named: as left out, or as one
    /// that may have lost words.
    #[test]
    fn an_opening_without_its_end_costs_one_cue() {
        let plain = |number| format!("line {number}");
        let others: Vec<usize> = (0..100).filter(|number| *number != 40).collect();
        let all: Vec<usize> = (0..100).collect();
        let at = At::Line(42);
        for opening in OPENINGS {
            let (read, lost, left_out) = hundred(plain, &format!("line 40{opening}"));
            assert_eq!((read, lost, left_out), (all.clone(), vec![at], None));

            let (read, lost, left_out) = hundred(plain, &format!("{opening} line 40"));
            // What a CDATA section says is for the screen.
            if opening == "<![CDATA[" {
                assert_eq!((read, lost, left_out), (all.clone(), vec![at], None));
            } else {
                assert_eq!((read, lost, left_out), (others.clone(), vec![], Some(at)));
            }
        }
    }

    /// The next cue has the same mark, and its end is not that of this one.
    #[test]
    fn an_end_is_not_borrowed_from_the_next_cue() {
        let cues: [(CueOf, &str); 5] = [
            (|n| format!("line {n}<!-- x -->"), "line 40<!-- x --"),
            (|n| format!("<!-- x -->line {n}"), "<!-- x -- >line 40"),
            (|n| format!("<![CDATA[line {n}]]>"), "<![CDATA[line 40]]"),
            (|n| format!("line {n}<?x y?>"), "line 40<?x y"),
            (|n| format!("line {n}"), "line 40<!x y"),
        ];
        for (cue, damaged) in cues {
            let (read, lost, left_out) = hundred(cue, damaged);
            let named: Vec<At> = lost.into_iter().chain(left_out).collect();
            assert_eq!(named, [At::Line(42)], "{damaged}");
            let others = (0..100).filter(|number| *number != 40);
            assert!(others.eq(read.into_iter().filter(|number| *number != 40)));
        }
    }

    #[test]
    fn times() {
        let film = "ttp:frameRate='24' ttp:frameRateMultiplier='1000 1001' ttp:subFrameRate='2'";
        for (root, written, wanted) in [
            ("", "00:00:01", Some(1_000_000)),
            ("", "00:00:01.5", Some(1_500_000)),
            ("", "499617:45:26.900", Some(1_798_623_926_900_000)),
            ("", "00:00:60", Some(60_000_000)),
            ("", "1.5h", Some(5_400_000_000)),
            ("", "2m", Some(120_000_000)),
            ("", " 0.25s ", Some(250_000)),
            ("", "1500ms", Some(1_500_000)),
            ("", "12.5", Some(12_500_000)),
            // Thirty frames and one tick, unless the document says otherwise.
            ("", "15f", Some(500_000)),
            ("", "00:00:01:15", Some(1_500_000)),
            ("", "3t", Some(3_000_000)),
            ("ttp:tickRate='10000000'", "123456789t", Some(12_345_678)),
            ("ttp:frameRate='25'", "00:00:01:05", Some(1_200_000)),
            ("ttp:frameRate='25'", "50t", Some(2_000_000)),
            (film, "24f", Some(1_001_000)),
            (film, "00:00:00:12.1", Some(521_354)),
            (film, "48t", Some(1_001_000)),
            (
                "ttp:frameRate='30' ttp:frameRateMultiplier='1000:1001'",
                "30f",
                Some(1_001_000),
            ),
            ("ttp:frameRate='0' ttp:tickRate='x'", "30f", Some(1_000_000)),
            ("", "", None),
            ("", "abc", None),
            ("", "00:00", None),
            ("", "00:60:00", None),
            ("", "00:00:61", None),
            ("", "00:00:01x", None),
            ("", "1x", None),
            ("", "-1s", None),
            ("", "999999999999999999h", None),
        ] {
            assert_eq!(clock(root).time(written), wanted, "{root} {written}");
        }
    }
}
