//! How much memory a playlist takes once its links are written out in full,
//! counted from the text before the parser sees it.
//!
//! The parser keeps every link as a full address, so `s.ts` in a playlist
//! that lives at an address of 8000 bytes costs 8000 bytes, once for every
//! segment. Neither the size of the text nor the number of segments bounds
//! that product; this count does.
//!
//! The count is made to err upwards, and it is of the memory a string has,
//! not of the bytes in it: a string that grows while it is put together
//! ends up with room for up to twice its length. What comes on top is a
//! fixed amount for every segment, which [`Limits::max_segments`] bounds.
//!
//! A link that is too long is refused as it stands in the text, before
//! anything is done with it, so that no single link can take much memory on
//! its way to a full address either.

use allmedia_hls::AttributeList;
use url::{Position, Url};

use crate::{Limits, StreamError, aside::Wanted, request::is_http};

/// The tags the parser reads as a list of attributes and that carry a link.
/// A key and a section are kept once, however many segments share them, but
/// each such line may bring a new one.
const LINK_TAGS: [&str; 5] = [
    "EXT-X-KEY",
    "EXT-X-MAP",
    "EXT-X-MEDIA",
    "EXT-X-I-FRAME-STREAM-INF",
    "EXT-X-SESSION-KEY",
];

/// Counted for each tag that is kept, beside its link and its text.
const TAG_COST: u64 = 128;
/// Counted for each attribute of the longest attribute list. The parser
/// holds one list at a time.
const ATTRIBUTE_COST: u64 = 64;
/// Counted for each entry of a `CODECS` list: a string of its own, however
/// short.
const CODEC_COST: u64 = 48;
/// How often the count looks whether it is still wanted.
const LINES_BETWEEN_CHECKS: usize = 1024;

/// The memory that `text` takes, once as it is and once more for what the
/// parser copies out of it (titles, names, codecs), and that of every link
/// in it, written out in full against `base`, the playlist's address.
///
/// # Errors
///
/// [`StreamError::PlaylistLinkTooLong`] at the first link that is longer
/// than [`Limits::max_link_bytes`] as it stands in the text, and
/// [`StreamError::LinksTooLarge`] as soon as the count passes
/// [`Limits::max_resolved_bytes`]. Also when the count is not wanted any more.
pub(crate) fn resolved_bytes(
    text: &str,
    base: &Url,
    limits: &Limits,
    wanted: &Wanted,
) -> Result<u64, StreamError> {
    let mut count = 2 * text.len() as u64;
    // Text without the header is no playlist, a web page say. The parser
    // refuses it at its first line and reads no link.
    if !text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with("#EXTM3U")
    {
        return Ok(count);
    }
    let mut longest_list: u64 = 0;
    // For segments that are a part of a file, the parser also keeps the set
    // of files. Parts of the same file mostly follow each other, and then
    // the set holds that link once.
    let mut is_part = false;
    let mut last_file = None;
    // Past this many link lines the parser stops with an error of its own,
    // whichever kind of playlist it is.
    let mut lines_left = limits
        .max_segments
        .max(allmedia_hls::Limits::default().max_entries);
    let bounded = |count: u64| {
        if count > limits.max_resolved_bytes {
            return Err(StreamError::LinksTooLarge {
                limit: limits.max_resolved_bytes,
            });
        }
        Ok(count)
    };
    let link_bytes = |line: usize, link: &str| {
        if link.len() > limits.max_link_bytes {
            return Err(StreamError::PlaylistLinkTooLong {
                line,
                limit: limits.max_link_bytes,
            });
        }
        Ok(written_out(link, base))
    };

    for (index, line) in text.lines().enumerate() {
        if index % LINES_BETWEEN_CHECKS == 0 {
            wanted.check()?;
        }
        let (number, line) = (index + 1, line.trim());
        if line.is_empty() {
            continue;
        }
        let Some(tag) = line.strip_prefix('#') else {
            let link = link_bytes(number, line)?;
            if lines_left == 0 {
                break;
            }
            lines_left -= 1;
            count = count.saturating_add(link);
            if std::mem::take(&mut is_part) && last_file != Some(line) {
                count = count.saturating_add(link);
                last_file = Some(line);
            }
            bounded(count)?;
            continue;
        };
        let (name, value) = tag.split_once(':').unwrap_or((tag, ""));
        let name = name.trim_end();
        if name == "EXT-X-BYTERANGE" {
            is_part = true;
            continue;
        }
        let has_link = LINK_TAGS.contains(&name);
        if has_link || name == "EXT-X-STREAM-INF" {
            let list = occurrences(tag, b'=') * ATTRIBUTE_COST;
            // Before the list is read below: reading takes that memory.
            longest_list = longest_list.max(bounded(list)?);
        }
        if has_link {
            let link = match AttributeList::parse(value).text("URI") {
                Some(link) => link_bytes(number, link)?,
                None => 0,
            };
            count = bounded(count.saturating_add(link).saturating_add(TAG_COST))?;
        }
        if name.ends_with("STREAM-INF") {
            count = count.saturating_add(occurrences(tag, b',') * CODEC_COST);
        }
    }
    bounded(count.saturating_add(longest_list))
}

/// The most memory `link` takes as a full address.
///
/// While it is put together a link is at most the address and its own
/// bytes, where a character that is not plain becomes `%XX` for each of its
/// bytes, and the string that holds it has room for twice that. A part that
/// `..` takes away again was written too, and leaves its room behind.
///
/// A link that may name a host is resolved here and measured on top. No
/// factor tells how long a host name gets: a sign that is no ASCII is first
/// replaced by the letters it stands for, up to six for one, and then
/// written in letters and digits, so four bytes can become seventeen.
fn written_out(link: &str, base: &Url) -> u64 {
    let start = if may_name_a_host(link) {
        let Ok(full) = base.join(link) else {
            // The parser does not keep it either.
            return 0;
        };
        // An http link that is written out as it stands fits the room it got
        // at the start, which is its own length. Other kinds of link may be
        // put together anew: a `file` link ends up with twice the room.
        if full.as_str() == link && is_http(&full) {
            return link.len() as u64;
        }
        full.as_str().len()
    } else if link.contains('#') {
        base.as_str().len()
    } else {
        // The address's own query, often a long signature, is not taken over.
        base[..Position::AfterPath].len()
    };
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~/?=&%:@,;+#".contains(&byte);
    let own: u64 = link
        .bytes()
        .map(|byte| if plain(byte) { 1 } else { 3 })
        .sum();
    2 * (start as u64 + own)
}

/// True for every link that does not take its host from the playlist's
/// address, and for some that do. `http:host/a` names one without any
/// slash, a backslash counts as a slash, and white space inside a link
/// counts as nothing.
fn may_name_a_host(link: &str) -> bool {
    let mut signs = link.chars().filter(|sign| *sign > ' ');
    let mut slash = || matches!(signs.next(), Some('/' | '\\'));
    link.contains(':') || (slash() && slash())
}

fn occurrences(text: &str, wanted: u8) -> u64 {
    text.bytes().filter(|byte| *byte == wanted).count() as u64
}

#[cfg(test)]
mod tests {
    use allmedia_hls::{Playlist, parse};

    use super::*;

    const ADDRESS: &str = "https://media.example/show/720p/index.m3u8";

    fn resolved_bytes(text: &str, base: &Url, limits: &Limits) -> Result<u64, StreamError> {
        Wanted::always(|wanted| super::resolved_bytes(text, base, limits, wanted))
    }

    /// An address of exactly `length` bytes.
    fn address(length: usize) -> Url {
        let start = "https://media.example/";
        let url = format!("{start}{}", "d".repeat(length - start.len()));
        Url::parse(&url).expect("a url")
    }

    fn count(text: &str, length: usize) -> u64 {
        resolved_bytes(text, &address(length), &Limits::default()).expect("within the limits")
    }

    #[test]
    fn a_segment_line_counts_as_the_address_and_itself() {
        let text = "#EXTM3U\n#EXTINF:4,\nseg-0.ts\n\n#EXTINF:4,\n  seg-1.ts\r\n# note\n";
        let twice = 2 * text.len() as u64;
        assert_eq!(count(text, 1000), twice + 2 * 2 * (1000 + 8));
        // Nothing in it is a link.
        let text = "#EXTM3U\n#EXTINF:4,a title\n#EXT-X-ENDLIST\n#seg-0.ts\n";
        assert_eq!(count(text, 1000), 2 * text.len() as u64);
        assert_eq!(count("", 1000), 0);
    }

    #[test]
    fn a_full_link_counts_as_itself_alone() {
        let text = "#EXTM3U\n#EXTINF:4,\nhttps://cdn.example/seg-0.ts\n";
        assert_eq!(count(text, 1000), 2 * text.len() as u64 + 28);
    }

    #[test]
    fn the_query_of_the_address_counts_only_where_it_is_taken_over() {
        let signed = format!("https://media.example/index.m3u8?sig={}", "a".repeat(1000));
        let base = Url::parse(&signed).expect("a url");
        assert!(written_out("seg-0.ts", &base) < 100);
        assert!(written_out("?b", &base) < 100);
        assert!(written_out("#b", &base) > 2000);
    }

    #[test]
    fn every_tag_with_a_link_counts_the_address() {
        for tag in [
            "EXT-X-MAP:URI=\"a\"",
            "EXT-X-KEY:METHOD=AES-128,URI=\"a\"",
            "EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"a\"",
            "EXT-X-I-FRAME-STREAM-INF:URI=\"a\"",
            "EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"a\"",
        ] {
            let count = count(&format!("#EXTM3U\n#{tag}\n"), 100_000);
            assert!(count > 200_000, "{tag}: {count}");
            assert!(count < 201_000, "{tag}: {count}");
        }
        assert!(count("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n", 100_000) < 1000);
        assert!(count("#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n", 100_000) < 1000);
    }

    #[test]
    fn parts_of_one_file_count_its_link_once_more_and_other_files_each_twice() {
        let part = |file: &str| format!("#EXTINF:4,\n#EXT-X-BYTERANGE:10@0\n{file}\n");
        let same = "#EXTM3U\n".to_owned() + &part("a.ts") + &part("a.ts") + &part("a.ts");
        assert_eq!(count(&same, 1000), 2 * same.len() as u64 + (3 + 1) * 2008);
        let other = "#EXTM3U\n".to_owned() + &part("a.ts") + &part("b.ts") + &part("c.ts");
        assert_eq!(count(&other, 1000), 2 * other.len() as u64 + (3 + 3) * 2008);
    }

    #[test]
    fn many_attributes_and_codecs_on_one_line_count() {
        let list = format!("#EXTM3U\n#EXT-X-MAP:URI=\"a\",{}\n", "A=1,".repeat(10_000));
        assert!(count(&list, 100) > 10_000 * ATTRIBUTE_COST);
        let codecs = format!(
            "#EXTM3U\n#EXT-X-STREAM-INF:CODECS=\"{}\"\n",
            "a,".repeat(10_000)
        );
        assert!(count(&codecs, 100) > 10_000 * CODEC_COST);
        // A list past the limit by itself is not even read.
        let limits = Limits {
            max_resolved_bytes: 10_000 * ATTRIBUTE_COST,
            ..Limits::default()
        };
        assert!(matches!(
            resolved_bytes(&list, &address(100), &limits),
            Err(StreamError::LinksTooLarge { .. })
        ));
    }

    #[test]
    fn a_link_longer_than_the_limit_is_refused_by_its_line() {
        let limits = Limits {
            max_link_bytes: 100,
            ..Limits::default()
        };
        let base = address(50);
        let long = "a".repeat(101);
        for tag in LINK_TAGS {
            let text = format!("#EXTM3U\n\n#{tag}:METHOD=AES-128,URI=\"{long}\"\n");
            let result = resolved_bytes(&text, &base, &limits);
            assert!(
                matches!(
                    result,
                    Err(StreamError::PlaylistLinkTooLong {
                        line: 3,
                        limit: 100
                    })
                ),
                "{tag}: {result:?}"
            );
        }
        let text = format!("#EXTM3U\n#EXTINF:4,\n{long}\n");
        assert!(matches!(
            resolved_bytes(&text, &base, &limits),
            Err(StreamError::PlaylistLinkTooLong { line: 3, .. })
        ));
        // As long as the limit, and long lines that are no link.
        let text = format!(
            "#EXTM3U\n#EXTINF:4,{long}\n#EXT-X-KEY:METHOD=AES-128,KEYFORMAT=\"{long}\"\n{}\n",
            &long[1..]
        );
        assert!(resolved_bytes(&text, &base, &limits).is_ok());
        // Not a playlist: the parser has the better word for it.
        let page = format!("<html>{long}</html>");
        assert!(resolved_bytes(&page, &base, &limits).is_ok());
    }

    /// No link takes more room in the parser than was counted. The
    /// address is as short as one can be, so it hides nothing.
    #[test]
    fn a_link_never_takes_more_room_than_its_count() {
        let links = [
            "seg-0.ts",
            "seg 0.ts?a=b c",
            "\u{fc}ber/\u{4e00}\u{4e8c}.ts?\u{430}=\u{430}#\u{fc}",
            "\"'^|`{}<>[]\\x?\"'^|`{}<>[]\\#\"'^|`{}<>[]\\",
            "https://cdn.example/x/seg-1.ts",
            "../../a.ts",
            "?a",
            "a@b",
            "/a",
            "\u{fffd}\u{fffd}\u{fffd}",
            "//=:=:=:=:=:=:=:=:=@h/a",
            "//1",
            "//4294967295",
            "//h",
            // Written out and taken away again.
            "\u{fc}\u{fc}\u{fc}\u{fc}\u{fc}\u{fc}\u{fc}\u{fc}/../a",
            "//h/\u{fc}\u{fc}\u{fc}\u{fc}\u{fc}\u{fc}\u{fc}\u{fc}/../a",
            // Written out as they stand, and yet a `file` link takes more.
            "skd://key-server.example/one/two/three/four/five",
            "data:text/plain;base64,QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=",
            "urn:uuid:94ce86fb-07ff-4f43-adb8-93d2fa968ca2",
            "file:///a/folder/with/a/long/name/and/a/file/seg-0.ts",
            "ftp://media.example/a/folder/with/a/long/name/seg-0.ts",
        ]
        .map(str::to_owned);
        // Host names that grow: each label a sign that stands for several
        // letters, plain, percent-encoded and after every way to begin.
        let hosts = ["\u{3316}.", "\u{337f}.", "\u{fc}.", "%E3%8C%96."].map(|label| {
            let host = label.repeat(200);
            [
                "//",
                "/\t/",
                "\\\\",
                "/\\",
                "http:",
                "HTTPS://",
                "ht\ttp:///",
                "//u@",
            ]
            .map(|start| format!("{start}{host}/a"))
        });
        for base in ["http://a/", ADDRESS] {
            let base = Url::parse(base).expect("a url");
            for link in links.iter().chain(hosts.iter().flatten()) {
                let text = format!("#EXTM3U\n#EXTINF:4,\n{link}\n#EXT-X-ENDLIST\n");
                let Ok(Playlist::Media(mut media)) = parse(&text, &base) else {
                    panic!("expected a media playlist for {link}");
                };
                let real = String::from(media.segments.remove(0).uri).capacity() as u64;
                let counted = written_out(link, &base);
                assert!(real <= counted, "{link}: {real} of {counted}");
            }
        }
        // The growth is there: seventeen bytes from four.
        let base = Url::parse(ADDRESS).expect("a url");
        assert!(written_out(&hosts[0][0], &base) > 2 * 200 * 17);
    }
}
