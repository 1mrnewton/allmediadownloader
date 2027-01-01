//! The list of an MP4 that says what the file is: `moov/udta/meta/ilst`.
//!
//! It is the one that Apple's programs write, and nearly all players read. Each
//! item has a name of four letters and its value in a box `data`, with a number
//! for what kind of value it is. Items have to be told apart by nothing but
//! their name, so what is not known here is kept as it is: a rating, a track
//! number, and the note about gapless playing that
//! [`gapless`](crate::gapless) writes.
//!
//! QuickTime has an older way: text beside the list, under the same names. It
//! is read where there is no list, and taken out when the list gets the same
//! word, or a file would say two things.
//!
//! A third way has names of any length, which are in a list of their own, `keys`,
//! and the items have numbers. Some programs write their words like that when
//! asked to. They are read, so that a copy keeps them, and not changed.
//!
//! Everything here works on the contents of a `moov` in memory.

use crate::{
    boxes::{Boxes, Broken, Part, boxed},
    heads::number,
    tags::{Cover, Picture, Said, fields, fields_mut, found, found_wide},
};

/// The names of the fields, in the order of [`fields`].
const NAMES: [&[u8; 4]; 5] = [b"\xA9nam", b"\xA9ART", b"\xA9alb", b"\xA9day", b"\xA9cmt"];
const COVER: &[u8; 4] = b"covr";
/// The same fields where names may have any length.
const KEYS: [&[u8]; 5] = [b"title", b"artist", b"album", b"date", b"comment"];

/// The most items a list may have. Those of real files have a few dozen. A
/// list with more is taken for a broken one.
const MOST_ITEMS: usize = 4096;

/// What `data` may hold.
const TEXT: u32 = 1;
const WIDE_TEXT: u32 = 2;
const JPEG: u32 = 13;
const PNG: u32 = 14;

/// Says that a `meta` holds such a list: the contents of its `hdlr`.
const KIND: &[u8] = b"\0\0\0\0\0\0\0\0mdirappl\0\0\0\0\0\0\0\0\0\0";

/// Why a list can't be changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trouble {
    /// The description of the movie is not well formed.
    Damaged,
    /// The file has its words in a list of another kind, with names of any
    /// length. There is room for only one.
    OtherKind,
}

/// What the file says about itself. Whatever can't be read says nothing. Where a
/// file has its words in several places, the first that has one says it.
pub(crate) fn read(movie: &[u8]) -> Said {
    let mut said = Said::default();
    for data in every(movie, b"udta") {
        for meta in every(data, b"meta").filter_map(Meta::of) {
            listed(&meta, &mut said);
        }
        for part in Boxes::of(data).map_while(Result::ok) {
            for (name, field) in NAMES.into_iter().zip(fields_mut(&mut said.text)) {
                if part.kind == *name && field.is_none() {
                    *field = quick_text(part.contents).and_then(found);
                }
            }
        }
    }
    said
}

/// Adds what a list says to what is known.
fn listed(meta: &Meta<'_>, said: &mut Said) {
    let names = meta.names();
    for item in &meta.items {
        if item.kind == *COVER && said.cover.is_none() {
            said.cover = values(item).find_map(|(_, bytes)| Cover::of(bytes));
        }
        for (name, field) in names.into_iter().zip(fields_mut(&mut said.text)) {
            if Some(item.kind) == name && field.is_none() {
                *field = text(item);
            }
        }
    }
}

/// The text of an item.
fn text(item: &Part<'_>) -> Option<String> {
    values(item).find_map(|(kind, bytes)| match kind {
        0 | TEXT => found(bytes),
        WIDE_TEXT => found_wide(bytes),
        _ => None,
    })
}

/// The contents of a `moov` with this in its list. What is set takes the place
/// of what the file had under the same name, and text that is empty only takes
/// it away. A list that is broken makes way for a new one. Free space among the
/// words goes: whoever writes the file knows where it is needed.
///
/// A file should have one `udta` and one list, and some have more. The new words
/// go into the first list, and the old ones are taken out of all of them, or
/// players would still show those.
pub(crate) fn change(movie: &[u8], said: &Said) -> Result<Vec<u8>, Trouble> {
    let mut out = Vec::with_capacity(movie.len() + 1024);
    if said.is_empty() {
        out.extend(movie);
        return Ok(out);
    }
    let all = || {
        let parts = Boxes::of(movie).map_while(Result::ok);
        parts.filter(|part| part.kind == *b"udta")
    };
    let home = all().find(|part| first(part.contents, b"meta").is_some());
    let home = home.or_else(|| all().next()).map(|part| part.at);
    for part in Boxes::of(movie) {
        let part = part.map_err(|Broken| Trouble::Damaged)?;
        if part.kind == *b"udta" {
            let is_home = home == Some(part.at);
            out.extend(boxed(b"udta", &data(part.contents, said, is_home)?));
        } else {
            part.put(&mut out);
        }
    }
    if home.is_none() {
        out.extend(boxed(b"udta", &data(b"", said, true)?));
    }
    Ok(out)
}

/// The contents of a `udta` without what is replaced, and with this in its list
/// if that is where it goes.
fn data(old: &[u8], said: &Said, is_home: bool) -> Result<Vec<u8>, Trouble> {
    let mut out = Vec::new();
    let mut is_written = !is_home;
    for part in Boxes::of(old).map_while(Result::ok) {
        match &part.kind {
            b"meta" => {
                out.extend(boxed(b"meta", &meta(part.contents, said, !is_written)?));
                is_written = true;
            }
            b"free" | b"skip" => {}
            kind if is_replaced(kind, said) => {}
            _ => part.put(&mut out),
        }
    }
    if !is_written {
        out.extend(boxed(b"meta", &meta(b"", said, true)?));
    }
    Ok(out)
}

/// The same for the contents of a `meta`, which has the list in it. One that the
/// new words don't go into never gets longer: a hostile file can have millions.
fn meta(old: &[u8], said: &Said, is_home: bool) -> Result<Vec<u8>, Trouble> {
    if is_other_kind(old) {
        return Err(Trouble::OtherKind);
    }
    let Meta {
        head,
        others,
        items,
    } = Meta::of(old).unwrap_or(NONE);
    let mut list = Vec::new();
    for item in items {
        if !is_replaced(&item.kind, said) {
            item.put(&mut list);
        }
    }
    if is_home {
        put(&mut list, said);
    }
    let mut meta = head.to_vec();
    // It comes first, and says what the rest is.
    if is_home && !others.iter().any(|part| part.kind == *b"hdlr") {
        meta.extend(boxed(b"hdlr", KIND));
    }
    for part in others {
        part.put(&mut meta);
    }
    if is_home || !list.is_empty() {
        meta.extend(boxed(b"ilst", &list));
    }
    Ok(meta)
}

/// Puts the items that say this behind others.
fn put(list: &mut Vec<u8>, said: &Said) {
    for (name, text) in NAMES.into_iter().zip(fields(&said.text)) {
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            list.extend(boxed(name, &value(TEXT, text.as_bytes())));
        }
    }
    if let Some(cover) = &said.cover {
        let kind = match cover.picture {
            Picture::Jpeg => JPEG,
            Picture::Png => PNG,
        };
        list.extend(boxed(COVER, &value(kind, &cover.bytes)));
    }
}

fn is_replaced(name: &[u8; 4], said: &Said) -> bool {
    let mut texts = NAMES.into_iter().zip(fields(&said.text));
    name == COVER && said.cover.is_some()
        || texts.any(|(field, text)| field == name && text.is_some())
}

/// A box `data` of this kind, in no language.
fn value(kind: u32, bytes: &[u8]) -> Vec<u8> {
    boxed(b"data", &[&kind.to_be_bytes()[..], &[0; 4], bytes].concat())
}

/// The values of an item, each with its kind.
fn values<'a>(item: &Part<'a>) -> impl Iterator<Item = (u32, &'a [u8])> + use<'a> {
    let parts = Boxes::of(item.contents).map_while(Result::ok);
    parts
        .filter(|part| part.kind == *b"data")
        .filter_map(|part| {
            let kind = u32::from_be_bytes(number(part.contents, 0)?);
            // Its language comes between.
            Some((kind & 0xFF_FFFF, part.contents.get(8..)?))
        })
}

/// The text in the older way: its length, its language, and the letters. Those
/// of languages below 1024 are in the alphabet of an old Mac, which is the same
/// as long as the text is plain.
fn quick_text(contents: &[u8]) -> Option<&[u8]> {
    let size = usize::from(u16::from_be_bytes(number(contents, 0)?));
    contents.get(4..)?.get(..size)
}

/// A `meta` with nothing in it.
const NONE: Meta<'static> = Meta {
    head: &[0; 4],
    others: Vec::new(),
    items: Vec::new(),
};

/// The contents of a `meta`.
struct Meta<'a> {
    /// Its version and flags, which QuickTime leaves out.
    head: &'a [u8],
    /// All parts but the list and free space. There are few.
    others: Vec<Part<'a>>,
    items: Vec<Part<'a>>,
}

impl<'a> Meta<'a> {
    /// `None` when it has more parts than make sense. A list that is broken or
    /// too long counts as none.
    fn of(contents: &'a [u8]) -> Option<Self> {
        let (head, rest) = split(contents);
        let mut meta = Self { head, ..NONE };
        let mut list = None;
        for part in Boxes::of(rest).map_while(Result::ok) {
            match &part.kind {
                b"ilst" => list = list.or(Some(part.contents)),
                b"free" | b"skip" => {}
                _ => meta.others.push(part),
            }
            if meta.others.len() > MOST_ITEMS {
                return None;
            }
        }
        let items = Boxes::of(list.unwrap_or_default()).take(MOST_ITEMS + 1);
        let items: Result<Vec<Part>, Broken> = items.collect();
        meta.items = items.unwrap_or_default();
        if meta.items.len() > MOST_ITEMS {
            meta.items.clear();
        }
        Some(meta)
    }

    /// What its items are called that say one of [`fields`]. Where the names are
    /// in `keys`, that is their number there, counted from one.
    fn names(&self) -> [Option<[u8; 4]>; 5] {
        let Some(keys) = self.others.iter().find(|part| part.kind == *b"keys") else {
            return NAMES.map(|name| Some(*name));
        };
        let mut names = [None; 5];
        // Its version and how many there are come first. Each has the form of a
        // box, whose kind says what sort of name it is.
        let keys = Boxes::of(keys.contents.get(8..).unwrap_or_default());
        for (number, key) in (1u32..).zip(keys.map_while(Result::ok)) {
            for (wanted, name) in KEYS.into_iter().zip(&mut names) {
                if key.kind == *b"mdta" && key.contents == wanted && name.is_none() {
                    *name = Some(number.to_be_bytes());
                }
            }
        }
        names
    }
}

/// The version and flags of a `meta`, and the boxes behind them.
fn split(contents: &[u8]) -> (&[u8], &[u8]) {
    if contents.get(4..8) == Some(b"hdlr") {
        return (&[], contents);
    }
    contents.split_at_checked(4).unwrap_or((&[0; 4], &[]))
}

/// Whether a `meta` says that it holds something else than such a list.
fn is_other_kind(contents: &[u8]) -> bool {
    let handler = first(split(contents).1, b"hdlr");
    let kind: Option<[u8; 4]> = handler.and_then(|handler| number(handler, 8));
    kind.is_some_and(|kind| kind != *b"mdir" && kind != [0; 4])
}

/// The contents of the first box of this kind.
fn first<'a>(bytes: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    every(bytes, kind).next()
}

/// The contents of every box of this kind, up to where the bytes are broken.
fn every<'a>(bytes: &'a [u8], kind: &[u8; 4]) -> impl Iterator<Item = &'a [u8]> + use<'a> {
    let kind = *kind;
    let parts = Boxes::of(bytes).map_while(Result::ok);
    parts
        .filter(move |part| part.kind == kind)
        .map(|part| part.contents)
}

#[cfg(test)]
mod tests {
    use allmedia_media::Tags;
    use cutlass_isobmff::Gapless;

    use super::*;
    use crate::gapless;

    const JPEG_BYTES: &[u8] = b"\xFF\xD8\xFF\xE0jpeg";
    const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1A\npng";

    /// Everything that can be said, in several scripts.
    fn all(cover: &[u8]) -> Said {
        let mut text = Tags::default();
        text.title = Some("Éléonore & 東京 🎬".into());
        text.artist = Some("Björk Guðmundsdóttir".into());
        text.album = Some("Αθήνα".into());
        text.date = Some("2024-05-17".into());
        text.comment = Some("two\nlines".into());
        Said {
            text,
            cover: Cover::of(cover),
        }
    }

    fn titled(title: &str) -> Said {
        let mut said = Said::default();
        said.text.title = Some(title.into());
        said
    }

    fn note() -> Vec<u8> {
        gapless::note(Gapless {
            priming: 2112,
            remainder: 346,
            valid: 66_150,
        })
    }

    /// The names of the items of a movie's list.
    fn items(movie: &[u8]) -> Vec<String> {
        let data = first(movie, b"udta").expect("a udta");
        let (_, rest) = split(first(data, b"meta").expect("a meta"));
        let list = first(rest, b"ilst").expect("a list");
        let items = Boxes::of(list).map(|item| item.expect("whole"));
        items
            .map(|item| item.kind.iter().map(|byte| char::from(*byte)).collect())
            .collect()
    }

    /// A movie with this in its `udta`.
    fn movie(data: &[u8]) -> Vec<u8> {
        [
            boxed(b"mvhd", &[7; 20]),
            boxed(b"udta", data),
            boxed(b"trak", b"\0\0\0\x08mdia"),
        ]
        .concat()
    }

    /// A `udta` whose list is this.
    fn listed(list: &[u8]) -> Vec<u8> {
        let meta = [&[0; 4][..], &boxed(b"hdlr", KIND), &boxed(b"ilst", list)].concat();
        boxed(b"meta", &meta)
    }

    fn item(name: &[u8; 4], text: &str) -> Vec<u8> {
        boxed(name, &value(TEXT, text.as_bytes()))
    }

    #[test]
    fn what_is_written_is_read_again() {
        for cover in [JPEG_BYTES, PNG_BYTES] {
            let said = all(cover);
            let plain = boxed(b"mvhd", &[7; 20]);
            let out = change(&plain, &said).expect("changed");
            assert!(out.starts_with(&plain));
            assert_eq!(read(&out), said);
            assert_eq!(
                items(&out),
                ["©nam", "©ART", "©alb", "©day", "©cmt", "covr"]
            );
        }
    }

    #[test]
    fn a_second_time_replaces_and_does_not_double() {
        let once = change(&movie(b""), &all(JPEG_BYTES)).expect("changed");
        assert_eq!(change(&once, &all(JPEG_BYTES)).expect("changed"), once);
        let twice = change(&once, &titled("other")).expect("changed");
        let mut expected = all(JPEG_BYTES);
        expected.text.title = Some("other".into());
        assert_eq!(read(&twice), expected);
        assert_eq!(items(&twice).len(), 6);
        // Text that is empty takes away what was there.
        let none = change(&twice, &titled("")).expect("changed");
        assert_eq!(read(&none).text.title, None);
        assert_eq!(items(&none).len(), 5);
    }

    #[test]
    fn what_is_not_replaced_stays() {
        let others = [
            boxed(b"trkn", &value(0, b"\0\0\0\x03\0\x0A\0\0")),
            item(b"\xA9nam", "old"),
            item(b"\xA9too", "an encoder"),
            item(b"\xA9nam", "older"),
        ];
        let more = boxed(b"Xtra", b"what a program adds");
        let data = [listed(&others.concat()), more.clone()].concat();
        let out = change(&movie(&data), &titled("new")).expect("changed");
        assert_eq!(read(&out).text.title.as_deref(), Some("new"));
        assert_eq!(items(&out), ["trkn", "©too", "©nam"]);
        for kept in [&others[0], &others[2], &more] {
            assert!(out.windows(kept.len()).any(|window| window == kept));
        }
        // The rest of the movie is where it was.
        let kinds: Vec<_> = Boxes::of(&out).flatten().map(|part| part.kind).collect();
        assert_eq!(kinds, [*b"mvhd", *b"udta", *b"trak"]);
    }

    #[test]
    fn old_words_are_taken_out_wherever_they_are() {
        let list = |words: &[(&[u8; 4], &str)]| {
            let items = words.iter().map(|(name, text)| item(name, text));
            listed(&items.collect::<Vec<_>>().concat())
        };
        let (title, encoder, artist) = (b"\xA9nam", b"\xA9too", b"\xA9ART");
        let bare = boxed(title, b"\0\x03\x55\xC4old");
        let cases = [
            // Two lists in one `udta`, and another `udta` with a list.
            [
                [
                    list(&[(title, "old"), (encoder, "1")]),
                    list(&[(title, "old"), (encoder, "2")]),
                ]
                .concat(),
                [list(&[(artist, "someone"), (title, "old")]), bare.clone()].concat(),
            ],
            // The first `udta` has no list.
            [bare, list(&[(artist, "someone"), (title, "old")])],
        ];
        for (case, encoders) in cases.into_iter().zip([2, 0]) {
            let old = case.map(|data| movie(&data)).concat();
            assert_eq!(read(&old).text.title.as_deref(), Some("old"));
            let out = change(&old, &titled("new")).expect("changed");
            let count = |what: &[u8]| out.windows(what.len()).filter(|some| *some == what).count();
            assert_eq!((count(title), count(b"old")), (1, 0));
            assert_eq!((count(encoder), count(artist)), (encoders, 1));
            let mut expected = titled("new");
            expected.text.artist = Some("someone".into());
            assert_eq!(read(&out), expected);
            // A second time finds it in the same place.
            assert_eq!(change(&out, &titled("new")).as_ref(), Ok(&out));
        }
    }

    #[test]
    fn the_note_of_gapless_playing_stays() {
        let note = note();
        let out = change(&note, &all(PNG_BYTES)).expect("changed");
        assert_eq!(items(&out)[0], "----");
        let text = b" 00000000 00000840 0000015A 0000000000010266";
        assert!(out.windows(text.len()).any(|window| window == text));
        assert_eq!(read(&out), all(PNG_BYTES));
    }

    #[test]
    fn nothing_to_say_changes_nothing() {
        let old = movie(&[listed(b"broken list"), boxed(b"free", &[0; 9])].concat());
        assert_eq!(change(&old, &Said::default()), Ok(old));
    }

    #[test]
    fn free_space_among_the_words_goes() {
        let meta = [
            &[0; 4][..],
            &boxed(b"hdlr", KIND),
            &boxed(b"ilst", &item(b"\xA9too", "x")),
            &boxed(b"free", &[0; 500]),
        ];
        let data = [boxed(b"meta", &meta.concat()), boxed(b"free", &[0; 500])];
        let out = change(&movie(&data.concat()), &titled("t")).expect("changed");
        assert!(out.len() < 300, "{}", out.len());
        assert_eq!(items(&out), ["©too", "©nam"]);
    }

    #[test]
    fn a_broken_list_makes_way_for_a_new_one() {
        let good = item(b"\xA9ART", "someone");
        let cut = &good[..good.len() - 1];
        let many = boxed(b"\xA9lyr", b"").repeat(100_000);
        for list in [cut, &[&good[..], b"\0\0\0\x01more"].concat(), &many] {
            let old = movie(&listed(list));
            assert_eq!(read(&old), Said::default());
            let out = change(&old, &titled("t")).expect("changed");
            assert_eq!(read(&out), titled("t"));
            assert_eq!(items(&out), ["©nam"]);
        }
        // So do words that are broken further out.
        for data in [
            &b"\xFF\xFF\xFF\xFFmeta"[..],
            &boxed(b"meta", b"ab"),
            b"12345678",
        ] {
            let out = change(&movie(data), &titled("t")).expect("changed");
            assert_eq!(read(&out), titled("t"));
        }
    }

    #[test]
    fn a_movie_that_is_damaged_is_not_changed() {
        let broken = [movie(b""), b"\xFF\xFF\xFF\xFFtrak".to_vec()].concat();
        assert_eq!(change(&broken, &titled("t")), Err(Trouble::Damaged));
    }

    #[test]
    fn a_value_that_makes_no_sense_says_nothing() {
        let list = [
            boxed(b"\xA9nam", b"no box in here"),
            boxed(b"\xA9ART", &boxed(b"data", b"\0\0")),
            boxed(b"\xA9alb", &value(21, &[7])),
            boxed(b"\xA9cmt", &value(TEXT, b"caf\xE9")),
            boxed(b"covr", &value(JPEG, b"<html>")),
            boxed(b"\xA9day", &value(WIDE_TEXT, &[0, b'1', 0, b'9'])),
        ];
        let said = read(&movie(&listed(&list.concat())));
        let mut expected = Said::default();
        expected.text.date = Some("19".into());
        assert_eq!(said, expected);
    }

    #[test]
    fn the_older_way_is_read_and_replaced() {
        let old = |name, text: &[u8]| {
            let size = u16::try_from(text.len()).expect("short").to_be_bytes();
            boxed(name, &[&size[..], &[0x55, 0xC4], text].concat())
        };
        let data = [
            old(b"\xA9nam", "Zoë".as_bytes()),
            old(b"\xA9ART", b"A"),
            old(b"\xA9mak", b"a camera"),
            // QuickTime ends the list like this.
            vec![0; 4],
        ];
        let before = movie(&data.concat());
        assert_eq!(read(&before).text.title.as_deref(), Some("Zoë"));
        let after = change(&before, &titled("new")).expect("changed");
        let said = read(&after);
        assert_eq!(said.text.title.as_deref(), Some("new"));
        assert_eq!(said.text.artist.as_deref(), Some("A"));
        assert!(!after.windows(3).any(|window| window == "oë".as_bytes()));
        assert!(after.windows(8).any(|window| window == b"a camera"));
    }

    #[test]
    fn the_short_form_of_quicktime_keeps_its_form() {
        // Without a version in front.
        let list = boxed(b"ilst", &item(b"\xA9ART", "A"));
        let meta = boxed(b"meta", &[boxed(b"hdlr", KIND), list].concat());
        let out = change(&movie(&meta), &titled("t")).expect("changed");
        assert_eq!(items(&out), ["©ART", "©nam"]);
        assert_eq!(read(&out).text.artist.as_deref(), Some("A"));
    }

    /// A movie with its words under names of any length.
    fn keyed(keys: &[u8], list: &[u8]) -> Vec<u8> {
        let kind = b"\0\0\0\0\0\0\0\0mdta\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let meta = [
            &[0; 4][..],
            &boxed(b"hdlr", kind),
            &boxed(b"keys", &[&[0; 8], keys].concat()),
            &boxed(b"ilst", list),
        ];
        movie(&boxed(b"meta", &meta.concat()))
    }

    #[test]
    fn a_list_with_long_names_is_read_and_not_changed() {
        let key = |name: &[u8]| boxed(b"mdta", name);
        let keys = [
            key(b"major_brand"),
            key(b"title"),
            boxed(b"udta", b"artist"),
            key(b"artist"),
            key(b"com.apple.quicktime.album"),
            key(b"date"),
        ];
        let number = |number: u8, text| item(&[0, 0, 0, number], text);
        let list = [
            number(1, "isom"),
            number(4, "someone"),
            number(3, "no one"),
            number(2, "Zoë 東京"),
            number(5, "an album"),
            number(6, "2024"),
            number(9, "nothing"),
        ];
        let old = keyed(&keys.concat(), &list.concat());
        let mut expected = titled("Zoë 東京");
        expected.text.artist = Some("someone".into());
        expected.text.date = Some("2024".into());
        assert_eq!(read(&old), expected);
        assert_eq!(change(&old, &titled("t")), Err(Trouble::OtherKind));
    }

    #[test]
    fn names_that_are_broken_say_nothing() {
        let list = item(&[0, 0, 0, 1], "t");
        let many = boxed(b"mdta", b"").repeat(100_000);
        for keys in [&b""[..], b"\xFF\xFF\xFF\xFFmdtatitle", b"\0\0", &many] {
            assert_eq!(read(&keyed(keys, &list)), Said::default());
        }
    }
}
