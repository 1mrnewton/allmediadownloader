//! Taking out of a tracker's message what it repeats of the tracker's link.
//!
//! A tracker that refuses a passkey may well repeat it, and not always just
//! as the link has it: alone or with what stands around it, in the other
//! letter case, with its percent signs undone. So the link is taken apart at
//! every sign that can end a key, and compared in a form that is the same
//! for all spellings.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ops::Range;

use super::link::Link;
use crate::magnet::percent::hex_digit;

/// Shorter parts of a link are words more often than they are keys.
const SHORTEST_SECRET: usize = 4;

/// Parts of a link that say nothing about the member, and without which a
/// message is hard to understand. Only what is exactly one of these may be
/// shown.
const COMMON: [&[u8]; 8] = [
    b"announce",
    b"announce.php",
    b"scrape",
    b"scrape.php",
    b"authkey",
    b"passkey",
    b"torrent",
    b"tracker",
];

/// What a link is taken apart at, first at the signs of the first set, then
/// also at those of the second, and so on. What is found at each step
/// counts, because a key can hold the signs of a later one.
const SEPARATORS: [&[u8]; 6] = [
    b"/&?",
    b";",
    b"=",
    b":",
    b".",
    b" !\"#$%'()*+,-<>@[\\]^_`{|}~",
];

/// How many bytes of a message are looked through. The rest is dropped: not
/// even this much is ever shown. It bounds the work that a long message and
/// a long link can make.
const MAX_LENGTH: usize = 2 * 1024;

/// A link longer than this is not taken apart, and nothing its tracker says
/// is shown. Real ones have some hundred bytes at most.
const MAX_LINK: usize = 8 * 1024;

/// `text`, a message of the tracker behind `link`, with `***` for all it
/// repeats of the login, the path and the query of the link.
///
/// The text has to be whole: what is left of a key that was cut off before
/// is not recognised.
pub(super) fn without_secrets(text: &[u8], link: &str) -> Vec<u8> {
    if link.len() > MAX_LINK {
        return b"***".to_vec();
    }
    let secrets = secrets(link);
    let shown = text.len().min(MAX_LENGTH);
    let mut hidden = vec![false; text.len()];
    // In both forms, because a percent sign of the message itself can stand
    // before a key, as in `100%abcdef`.
    for letters in [Letters::plain(text), Letters::decoded(text)] {
        for (start, place) in letters.places.iter().enumerate() {
            if place.start >= shown {
                break;
            }
            let rest = &letters.bytes[start..];
            // The longest is the first.
            if let Some(secret) = secrets.iter().find(|secret| rest.starts_with(secret)) {
                let last = &letters.places[start + secret.len() - 1];
                hidden[place.start..last.end].fill(true);
            }
        }
    }

    let mut out = Vec::with_capacity(shown);
    let mut before = false;
    for (byte, hidden) in text.iter().zip(hidden).take(shown) {
        if !hidden {
            out.push(*byte);
        } else if !before {
            out.extend_from_slice(b"***");
        }
        before = hidden;
    }
    out
}

/// Every part of the link that can be a secret, the longest first.
fn secrets(link: &str) -> Vec<Vec<u8>> {
    let Some(link) = Link::parse(link) else {
        return Vec::new();
    };
    let mut found = BTreeSet::new();
    for text in [link.login(), link.path, link.query.unwrap_or_default()] {
        for text in [
            Letters::plain(text.as_bytes()),
            Letters::decoded(text.as_bytes()),
        ] {
            add(&mut found, &text.bytes);
            for step in 1..=SEPARATORS.len() {
                let separators = SEPARATORS[..step].concat();
                for part in text.bytes.split(|byte| separators.contains(byte)) {
                    add(&mut found, part);
                    // The word can stand before a key with nothing between.
                    let word = [&b"announce"[..], b"scrape"]
                        .iter()
                        .find_map(|word| part.strip_prefix(*word));
                    add(&mut found, word.unwrap_or_default());
                }
            }
        }
    }
    let mut secrets: Vec<_> = found.into_iter().collect();
    secrets.sort_by_key(|secret| Reverse(secret.len()));
    secrets
}

fn add(found: &mut BTreeSet<Vec<u8>>, part: &[u8]) {
    for part in [part, &Letters::decoded(part).bytes] {
        if part.len() >= SHORTEST_SECRET && !COMMON.contains(&part) {
            found.insert(part.to_vec());
        }
    }
}

/// Text in a form to compare: ASCII letters are small, and a plus is a space.
#[derive(Default)]
struct Letters {
    bytes: Vec<u8>,
    /// Where each of the bytes stands in the text.
    places: Vec<Range<usize>>,
}

impl Letters {
    /// Percent signs stay as they are.
    fn plain(text: &[u8]) -> Self {
        let mut letters = Self::default();
        for (index, byte) in text.iter().enumerate() {
            letters.push(*byte, index..index + 1);
        }
        letters
    }

    /// Percent signs are undone, also those that come out of undoing others:
    /// what was escaped twice is the same as well.
    fn decoded(text: &[u8]) -> Self {
        let mut letters = Self::default();
        for (index, byte) in text.iter().enumerate() {
            letters.push(*byte, index..index + 1);
            while let [.., b'%', high, low] = letters.bytes[..]
                && let Some((high, low)) = hex_digit(high).zip(hex_digit(low))
            {
                let start = letters.bytes.len() - 3;
                let place = letters.places[start].start..index + 1;
                letters.bytes.truncate(start);
                letters.places.truncate(start);
                letters.push(high << 4 | low, place);
            }
        }
        letters
    }

    fn push(&mut self, byte: u8, place: Range<usize>) {
        let byte = if byte == b'+' { b' ' } else { byte };
        self.bytes.push(byte.to_ascii_lowercase());
        self.places.push(place);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaned(text: &str, link: &str) -> String {
        String::from_utf8(without_secrets(text.as_bytes(), link)).unwrap()
    }

    #[test]
    fn a_message_loses_what_it_repeats_of_the_link() {
        let link =
            "https://user:hunter22@t.example/0123abcd/announce?passkey=k%2Fey77&uid=12&bareword";
        assert_eq!(
            cleaned(
                "announce: 0123abcd is unknown, k/ey77 or k%2Fey77 too",
                link
            ),
            "announce: *** is unknown, *** or *** too"
        );
        assert_eq!(cleaned("hunter22 bareword 12", link), "*** *** 12");
        assert_eq!(cleaned("as it was", "no link"), "as it was");
        assert_eq!(
            cleaned("bad passkey for this torrent", link),
            "bad passkey for this torrent"
        );
        assert_eq!(
            cleaned("see https://t.example/0123abcd/announce?uid=12", link),
            "see https://t.example***?***"
        );
    }

    #[test]
    fn a_key_is_found_wherever_it_stands_in_the_link() {
        for tail in [
            "/SECRETKEY/announce",
            "/a?passkey=SECRETKEY",
            "/a?SECRETKEY",
            "/a?SECRETKEY=",
            "/a?SECRETKEY=1",
            "/a?=SECRETKEY",
            "/a?a=1;passkey=SECRETKEY",
            "/announce?a=b=SECRETKEY",
            "/a?a=1%3Bpasskey%3DSECRETKEY",
            "/a?u=1?passkey=SECRETKEY",
            "/SECRETKEY.announce",
            "/announce.SECRETKEY",
            "/announce.php/x:SECRETKEY",
            "/announce.php/SECRETKEY",
            "/announce-SECRETKEY",
            "/announce_SECRETKEY",
            "/announceSECRETKEY",
            "/scrapeSECRETKEY",
            "/a?passkey=announceSECRETKEY",
            "/a?passkey=me,SECRETKEY",
            "/a?passkey=me|SECRETKEY",
            "/a/~SECRETKEY",
        ] {
            let link = format!("http://t.example{tail}");
            for text in ["SECRETKEY", "announceSECRETKEY", "secretkey", tail] {
                let text = cleaned(&format!("no: {text}."), &link);
                assert!(text.starts_with("no: "), "{link}: {text}");
                let shown = text.to_lowercase();
                assert!(
                    !shown.contains("secret") && !shown.contains("key"),
                    "{link}: {text}"
                );
            }
        }
        let link = "http://SECRETKEY@t.example/";
        assert_eq!(cleaned("who is SECRETKEY?", link), "who is ***?");
    }

    #[test]
    fn a_key_is_found_in_every_spelling() {
        for (key, spellings) in [
            (
                "k%2Fey77abc",
                &["k%2fey77abc", "K/EY77ABC", "k%252Fey77abc", "%6b%2fey77abc"][..],
            ),
            (
                "ABCDEF0123456789",
                &["abcdef0123456789", "%41bcdef0123456789"],
            ),
            ("abc%20def99", &["abc+def99", "abc def99", "ABC%20DEF99"]),
            ("abc+def99", &["abc%20def99", "abc def99"]),
            ("ab-cd.ef_gh", &["ab-cd.ef_gh", "AB%2Dcd%2Eef%5Fgh"]),
            ("caf%C3%A9s", &["cafés", "caf%c3%a9s"]),
        ] {
            for link in [
                format!("http://t.example/{key}/announce"),
                format!("http://t.example/announce?passkey={key}"),
            ] {
                for spelling in spellings.iter().chain([&key]) {
                    let text = format!("<{spelling}> is unknown");
                    assert_eq!(cleaned(&text, &link), "<***> is unknown", "{link}: {text}");
                }
            }
        }
    }

    #[test]
    fn a_percent_sign_of_the_message_does_not_hide_a_key() {
        let link = "http://t.example/abcdef99/announce";
        assert_eq!(cleaned("100%abcdef99", link), "100%***");
        assert_eq!(cleaned("100% abcdef99 %", link), "100% *** %");
    }

    #[test]
    fn keys_that_overlap_go_together() {
        let link = "http://t.example/abcdef/defghi";
        assert_eq!(cleaned("<abcdefghi>", link), "<***>");
    }

    #[test]
    fn a_long_message_ends_early_but_not_within_a_key() {
        let link = "http://t.example/0123456789abcdef/announce";
        for before in MAX_LENGTH - 17..MAX_LENGTH {
            let text = format!("{}0123456789abcdef and more", "x".repeat(before));
            let cleaned = cleaned(&text, link);
            assert!(cleaned.starts_with(&"x".repeat(before)));
            assert!(cleaned[before..].starts_with("***"), "{before}");
            assert!(!cleaned.contains('0') && !cleaned.contains("more"));
        }
    }

    #[test]
    fn the_tracker_of_a_huge_link_is_not_quoted() {
        let key = "k".repeat(MAX_LINK);
        let link = format!("udp://t.example:80/{key}");
        assert_eq!(cleaned("unknown: kkkk", &link), "***");
    }
}
