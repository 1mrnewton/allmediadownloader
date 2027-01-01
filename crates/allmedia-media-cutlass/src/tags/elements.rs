//! The words in a WebM or Matroska file.
//!
//! The title has a place of its own among what the file says of itself
//! (`Info`). All else is in `Tags`: groups of names and values, each of which
//! says whether it is about the whole file or a track, a chapter or an attached
//! file. Names are in capitals by convention and read without regard to it.
//!
//! Cutlass's writer has neither, so what a copy has to say goes into `Tags`, the
//! title with it, where there is room between the tracks and the media.

use cutlass_matroska::{
    ebml::{self, Children, put_bytes, put_master},
    ids,
};

use crate::tags::{Said, fields, fields_mut, found};

// Elements of RFC 9559 that Cutlass has no name for.
const TAG: u32 = 0x7373;
const TARGETS: u32 = 0x63C0;
const SIMPLE_TAG: u32 = 0x67C8;
const TAG_NAME: u32 = 0x45A3;
const TAG_STRING: u32 = 0x4487;
/// The numbers of what a group is about, if it is not the file: a track, an
/// edition, a chapter, an attached file.
const UIDS: [u32; 4] = [0x63C5, 0x63C9, 0x63C4, 0x63C6];

/// The names of the fields, in the order of [`fields`]. The date has another by
/// the book, which is read as well; this is what players and ffmpeg use.
const NAMES: [&str; 5] = ["TITLE", "ARTIST", "ALBUM", "DATE", "COMMENT"];
const DATE_RELEASED: &str = "DATE_RELEASED";

/// The most elements that are looked at in a list. Real ones have a few dozen.
const MOST: usize = 4096;

/// What a file says about itself, from the contents of its `Info` and of its
/// `Tags`. What can't be read says nothing.
pub(crate) fn read(info: &[u8], tags: &[u8]) -> Said {
    let mut said = Said::default();
    let mut parts = parts(info);
    if let Some((_, title)) = parts.find(|(id, _)| *id == ids::TITLE) {
        said.text.title = found(ebml::text(title));
    }
    for (_, tag) in self::parts(tags).filter(|(id, _)| *id == TAG) {
        if is_about_a_part(tag) {
            continue;
        }
        for (_, simple) in self::parts(tag).filter(|(id, _)| *id == SIMPLE_TAG) {
            let find = |wanted| self::parts(simple).find(|(id, _)| *id == wanted);
            let (Some((_, name)), Some((_, text))) = (find(TAG_NAME), find(TAG_STRING)) else {
                continue;
            };
            let name = ebml::text(name);
            let is = |wanted: &str| name.eq_ignore_ascii_case(wanted.as_bytes());
            for (wanted, field) in NAMES.into_iter().zip(fields_mut(&mut said.text)) {
                let is_wanted = is(wanted) || wanted == "DATE" && is(DATE_RELEASED);
                if is_wanted && field.is_none() {
                    *field = found(ebml::text(text));
                }
            }
        }
    }
    said
}

/// The elements in the contents of another, up to the first that is broken.
fn parts(contents: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let parts = Children::new(contents).map_while(Result::ok).take(MOST);
    parts.map(|part| (part.id, part.data))
}

/// Whether a group says something of a track or the like, and not of the file.
fn is_about_a_part(tag: &[u8]) -> bool {
    let targets = parts(tag).filter(|(id, _)| *id == TARGETS);
    targets
        .flat_map(|(_, targets)| parts(targets))
        .any(|(id, number)| UIDS.contains(&id) && number.iter().any(|byte| *byte != 0))
}

/// The element that says this, whole. Empty when there is nothing to say.
pub(crate) fn element(said: &Said) -> Vec<u8> {
    let mut all = Vec::new();
    for (name, text) in NAMES.into_iter().zip(fields(&said.text)) {
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            continue;
        };
        let mut simple = Vec::new();
        put_bytes(&mut simple, TAG_NAME, name.as_bytes());
        put_bytes(&mut simple, TAG_STRING, text.as_bytes());
        put_master(&mut all, SIMPLE_TAG, &simple);
    }
    if all.is_empty() {
        return all;
    }
    let (mut tag, mut out) = (Vec::new(), Vec::new());
    // About the whole file: about nothing in it.
    put_master(&mut tag, TARGETS, &[]);
    tag.extend(all);
    let mut tags = Vec::new();
    put_master(&mut tags, TAG, &tag);
    put_master(&mut out, ids::TAGS, &tags);
    out
}

#[cfg(test)]
mod tests {
    use allmedia_media::Tags;

    use super::*;

    fn simple(name: &str, text: &[u8]) -> Vec<u8> {
        let (mut simple, mut out) = (Vec::new(), Vec::new());
        put_bytes(&mut simple, TAG_NAME, name.as_bytes());
        put_bytes(&mut simple, TAG_STRING, text);
        put_master(&mut out, SIMPLE_TAG, &simple);
        out
    }

    fn tag(targets: &[u8], simples: &[Vec<u8>]) -> Vec<u8> {
        let (mut tag, mut out) = (Vec::new(), Vec::new());
        put_master(&mut tag, TARGETS, targets);
        tag.extend(simples.concat());
        put_master(&mut out, TAG, &tag);
        out
    }

    fn all() -> Said {
        let mut said = Said::default();
        said.text.title = Some("Éléonore & 東京".into());
        said.text.artist = Some("someone".into());
        said.text.album = Some("Αθήνα".into());
        said.text.date = Some("2024-05-17".into());
        said.text.comment = Some("two\nlines".into());
        said
    }

    #[test]
    fn what_is_written_is_read_again() {
        let element = element(&all());
        let mut parts = Children::new(&element);
        let tags = parts.next().expect("one").expect("whole");
        assert_eq!(tags.id, ids::TAGS);
        assert!(parts.next().is_none());
        assert_eq!(read(&[], tags.data), all());
        assert!(super::element(&Said::default()).is_empty());
    }

    #[test]
    fn the_title_of_the_file_comes_first() {
        let mut info = Vec::new();
        put_bytes(&mut info, ids::MUXING_APP, b"a program");
        put_bytes(&mut info, ids::TITLE, "Zoë\0\0".as_bytes());
        let tags = tag(&[], &[simple("title", b"another"), simple("Artist", b"A")]);
        let said = read(&info, &tags);
        assert_eq!(said.text.title.as_deref(), Some("Zoë"));
        assert_eq!(said.text.artist.as_deref(), Some("A"));
        let said = read(&[], &tags);
        assert_eq!(said.text.title.as_deref(), Some("another"));
    }

    #[test]
    fn words_about_a_track_are_not_about_the_file() {
        let mut track = Vec::new();
        put_bytes(&mut track, UIDS[0], &[0, 7]);
        let mut whole = Vec::new();
        put_bytes(&mut whole, UIDS[0], &[0, 0]);
        put_bytes(&mut whole, 0x68CA, &[50]);
        let tags = [
            tag(&track, &[simple("TITLE", b"of a track")]),
            tag(&whole, &[simple("DATE_RELEASED", b"2024")]),
        ];
        let mut expected = Tags::default();
        expected.date = Some("2024".into());
        assert_eq!(read(&[], &tags.concat()).text, expected);
    }

    #[test]
    fn what_is_broken_says_nothing() {
        let good = tag(&[], &[simple("ARTIST", b"A"), simple("TITLE", b"caf\xE9")]);
        let bad = [&good[..], &[0x73, 0x73, 0x88, 1]].concat();
        let said = read(b"\x7B\xA9\xFF", &bad);
        let mut expected = Tags::default();
        expected.artist = Some("A".into());
        assert_eq!(said.text, expected);
        let many = vec![simple("X", b""); MOST + 1];
        let many = tag(&[], &[many.concat(), simple("TITLE", b"late")]);
        assert_eq!(read(&[], &many), Said::default());
        // A list cut off at any byte.
        for end in 0..good.len() {
            read(&good[..end], &good[..end]);
        }
    }
}
