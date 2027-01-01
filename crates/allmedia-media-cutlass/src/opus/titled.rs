//! The words of an Ogg Opus file.
//!
//! They are the second packet of the stream (`OpusTags`): who made it, and then
//! names and values. Cutlass's writer gives that packet a page of its own and
//! puts no words into it. So its output runs through here, and that page is
//! written anew.
//!
//! It stays one page, because the pages behind it are numbered: 65,025 bytes. Of
//! longer words the last are cut off.

use std::io::{self, Write};

use allmedia_media::Tags;
use cutlass_ogg::{
    OpusTags, VENDOR,
    page::{self, encode, lacing_for},
};

use crate::tags::{Said, fields, fields_mut, found};

/// The most that fits into a packet that has a page for itself.
const MOST: usize = 255 * 255 - 1;

/// What the comments are called that say this, in the order of [`fields`]. The
/// last is the usual one for it, and some programs have another.
const NAMES: [&str; 5] = ["TITLE", "ARTIST", "ALBUM", "DATE", "DESCRIPTION"];
const COMMENT: &str = "COMMENT";

/// What the comments of a file say about it.
pub(super) fn read(comments: &[String]) -> Said {
    let mut said = Said::default();
    for comment in comments {
        let Some((name, text)) = comment.split_once('=') else {
            continue;
        };
        for (wanted, field) in NAMES.into_iter().zip(fields_mut(&mut said.text)) {
            let is = |wanted: &str| name.eq_ignore_ascii_case(wanted);
            let is_wanted = is(wanted) || wanted == "DESCRIPTION" && is(COMMENT);
            if is_wanted && field.is_none() {
                *field = found(text.as_bytes());
            }
        }
    }
    said
}

/// The packet that says this.
fn packet(tags: &Tags) -> Vec<u8> {
    let mut all = OpusTags {
        vendor: VENDOR.to_owned(),
        ..OpusTags::default()
    };
    let mut left = MOST - all.encode().len();
    for (name, text) in NAMES.into_iter().zip(fields(tags)) {
        // Its length, and the sign between the two.
        let least = 4 + name.len() + 1;
        let Some(text) = text.filter(|text| !text.is_empty() && left > least) else {
            continue;
        };
        let text = &text[..text.floor_char_boundary(left - least)];
        left -= least + text.len();
        all.comments.push(format!("{name}={text}"));
    }
    all.encode()
}

/// What is written by Cutlass, with these words in it.
pub(super) struct Titled<W> {
    inner: W,
    /// The packet with the words, until it is written.
    packet: Option<Vec<u8>>,
}

impl<W> Titled<W> {
    pub(super) fn new(inner: W, said: &Said) -> Self {
        Self {
            inner,
            packet: (!said.text.is_empty()).then(|| packet(&said.text)),
        }
    }

    pub(super) fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for Titled<W> {
    /// Cutlass writes a page at a time.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.packet.is_some()
            && let Some(header) = page::parse_header(bytes)
            && header.sequence == 1
            && let Some(packet) = self.packet.take()
        {
            let lacing = lacing_for(packet.len());
            let page = encode(
                header.flags,
                header.granule,
                header.serial,
                header.sequence,
                &lacing,
                &packet,
            );
            self.inner.write_all(&page)?;
            return Ok(bytes.len());
        }
        self.inner.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comments(packet: &[u8]) -> Vec<String> {
        OpusTags::parse(packet, 0, false).expect("tags").comments
    }

    #[test]
    fn what_is_written_is_read_again() {
        let mut said = Said::default();
        said.text.title = Some("Zoë = 東京".into());
        said.text.artist = Some("someone".into());
        said.text.album = Some(String::new());
        said.text.date = Some("2024".into());
        said.text.comment = Some("two\nlines".into());
        let packet = packet(&said.text);
        said.text.album = None;
        assert_eq!(read(&comments(&packet)), said);
    }

    #[test]
    fn names_are_read_in_any_case_and_the_first_counts() {
        let said =
            |all: &[&str]| read(&all.iter().map(|one| (*one).to_owned()).collect::<Vec<_>>());
        let one = said(&["encoder=x", "title=a", "TITLE=b", "no sign", "Comment=c"]);
        assert_eq!(one.text.title.as_deref(), Some("a"));
        assert_eq!(one.text.comment.as_deref(), Some("c"));
        assert!(said(&["=", "ARTIST="]).is_empty());
    }

    #[test]
    fn words_that_are_too_long_are_cut_and_stay_one_page() {
        let mut tags = Tags::default();
        tags.title = Some("t".into());
        tags.comment = Some("é".repeat(40_000));
        let packet = packet(&tags);
        assert!(
            (MOST - 1..=MOST).contains(&packet.len()),
            "{}",
            packet.len()
        );
        assert!(lacing_for(packet.len()).len() <= 255);
        let all = comments(&packet);
        assert_eq!(all[0], "TITLE=t");
        assert!(all[1].ends_with('é'));
        // Nothing is left for what comes after.
        tags.title = tags.comment.clone();
        assert_eq!(comments(&super::packet(&tags)).len(), 1);
    }

    #[test]
    fn only_the_page_with_the_words_is_another() {
        let mut said = Said::default();
        said.text.title = Some("t".into());
        let page = |sequence, body: &[u8]| encode(0, 0, 7, sequence, &lacing_for(body.len()), body);
        let (first, second, third) = (page(0, b"head"), page(1, b"tags"), page(2, b"sound"));
        let mut titled = Titled::new(Vec::new(), &said);
        for page in [&first, &second, &third] {
            titled.write_all(page).expect("written");
        }
        let all = titled.into_inner();
        let all = all.strip_prefix(&first[..]).expect("the first");
        let words = all.strip_suffix(&third[..]).expect("the third");
        let header = page::parse_header(words).expect("a page");
        assert!(page::verify(words, &header));
        assert_eq!((header.serial, header.sequence), (7, 1));
        assert_eq!(
            comments(&words[words.len() - usize::from(words[27])..]),
            ["TITLE=t"]
        );

        let mut plain = Titled::new(Vec::new(), &Said::default());
        plain.write_all(&second).expect("written");
        assert_eq!(plain.into_inner(), second);
    }
}
