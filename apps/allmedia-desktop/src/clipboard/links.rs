//! Which copied text is worth an offer, by the text alone, and what may be
//! shown of it.

use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
};

use allmedia_core::{CoreHandle, LinkKind, Url, settings::Category};

use crate::{
    format,
    sheet::{bare, bare_text, cut, decoded},
};

/// A text with more bytes than this is not looked into, whatever it is. Links
/// are far shorter, and so is any handful of them.
pub(super) const MOST_TEXT: usize = 64 * 1024;

/// More links than this in one text are a list for the link field, and no
/// offer.
const MOST_LINKS: usize = 200;

/// How many characters of a host and of a name the banner has room for.
const HOST_ROOM: usize = 32;
const NAME_ROOM: usize = 48;

const LEFT_OUT: &str = "…";

/// Stands for a link where it need not be known, only told from others. It is
/// made with a secret of this run, so it says nothing about the link.
pub(super) type Key = u64;

/// A link that may be offered.
pub(super) struct Copied {
    /// As it was copied, for the core.
    pub(super) link: String,
    pub(super) key: Key,
    pub(super) shown: Shown,
}

/// What the banner shows of a link: never its login, its query or what comes
/// after its `#`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// Its host and the last part of its path.
    Link(String),
    /// The name that a magnet link gives its torrent.
    Magnet(Option<String>),
}

/// The links in a text that is nothing but links, each of them worth an offer.
/// None at all if there is anything else in it.
pub(super) fn worth_offering(
    text: &str,
    core: &CoreHandle,
    categories: &[Category],
    known: &Known,
) -> Vec<Copied> {
    if text.len() > MOST_TEXT {
        return Vec::new();
    }
    let mut links: Vec<Copied> = Vec::new();
    for word in text.split_whitespace() {
        let Some(shown) = shown(word, core, categories) else {
            return Vec::new();
        };
        let Some(key) = key(word, core, &known.secret) else {
            return Vec::new();
        };
        if links.iter().any(|link| link.key == key) {
            continue;
        }
        if links.len() == MOST_LINKS {
            return Vec::new();
        }
        links.push(Copied {
            link: word.to_owned(),
            key,
            shown,
        });
    }
    links
}

/// What is shown of a link that is worth an offer. `None` for any other text:
/// a word, a page that may be anything, or a page of a known site from which
/// nothing is ever downloaded.
fn shown(word: &str, core: &CoreHandle, categories: &[Category]) -> Option<Shown> {
    let kind = core.link_kind(word)?;
    if let LinkKind::Magnet { name, .. } = kind {
        return Some(Shown::Magnet(name.as_deref().and_then(clean)));
    }
    let link = Url::parse(word).ok()?;
    match kind {
        LinkKind::OnSite => Some(Shown::Link(place(&link))),
        LinkKind::Other if is_file(&link, categories) => Some(Shown::Link(place(&link))),
        _ => None,
    }
}

/// Whether the path of a link ends in one of the file types that the user has
/// a category for.
fn is_file(link: &Url, categories: &[Category]) -> bool {
    let last = link.path_segments().and_then(|mut parts| parts.next_back());
    let name = last.and_then(decoded).unwrap_or_default();
    // Without a host: that one's downloads go to a certain folder makes no
    // file of a page there.
    categories.iter().any(|one| one.matches(&name, None))
}

/// `example.com/…/file.zip`
fn place(link: &Url) -> String {
    let bare = bare(link);
    let host = tail(&format::host(&bare).unwrap_or_default(), HOST_ROOM);
    let path = bare.split_once("://").map_or("", |(_, rest)| rest);
    let parts = path.split('/').skip(1).filter(|part| !part.is_empty());
    let parts: Vec<&str> = parts.collect();
    let name = |raw: &str| clean(&decoded(raw).unwrap_or_else(|| raw.to_owned()));
    match (parts.len(), parts.last().and_then(|last| name(last))) {
        (1, Some(name)) => format!("{host}/{name}"),
        (_, Some(name)) => format!("{host}/{LEFT_OUT}/{name}"),
        (_, None) => host,
    }
}

/// A name out of a link, which is a stranger's: in one line, without what
/// hides or turns the text, and no longer than there is room for. Nor is there
/// a login or a query in it that was encoded to look like a name.
fn clean(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .filter(|c| !format::is_hidden(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let name = bare_text(&name)?;
    // `file.zip;session=1`: what a path says to the server, and not a name.
    let name = match name.split_once(';') {
        Some((name, said)) if said.contains('=') => name,
        _ => &*name,
    };
    let name: Vec<char> = name.trim().chars().collect();
    let has_room = |name: &str| name.chars().count() <= NAME_ROOM;
    (!name.is_empty()).then(|| cut("", &name, &has_room))
}

/// The end of a host that is too long: whose it is stands there.
fn tail(host: &str, room: usize) -> String {
    let chars = host.chars().count();
    if chars <= room {
        return host.to_owned();
    }
    let end: String = host.chars().skip(chars + 1 - room).collect();
    format!("{LEFT_OUT}{end}")
}

/// The same for two links that lead to the same: what a page is asked for
/// after its `#` stays with the browser, and a torrent is known by its hash.
/// `None` for a text that is no link.
pub(super) fn key(link: &str, core: &CoreHandle, secret: &RandomState) -> Option<Key> {
    let link = link.trim();
    if format::is_magnet(link) {
        return match core.link_kind(link)? {
            LinkKind::Magnet { info_hash, .. } => Some(secret.hash_one(info_hash)),
            _ => None,
        };
    }
    let mut link = Url::parse(link).ok()?;
    link.set_fragment(None);
    Some(secret.hash_one(link.as_str()))
}

/// The links that are not offered any more, for as long as the app runs. The
/// oldest are forgotten when there are too many.
#[derive(Default)]
pub(super) struct Known {
    pub(super) secret: RandomState,
    keys: VecDeque<Key>,
}

impl Known {
    const MOST: usize = 1000;

    pub(super) fn note(&mut self, key: Key) {
        if self.has(key) {
            return;
        }
        if self.keys.len() == Self::MOST {
            self.keys.pop_front();
        }
        self.keys.push_back(key);
    }

    pub(super) fn has(&self, key: Key) -> bool {
        self.keys.contains(&key)
    }
}
