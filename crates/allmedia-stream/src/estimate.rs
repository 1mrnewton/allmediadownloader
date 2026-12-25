//! How large a playlist gets once its links are written out in full,
//! counted from the text before the parser sees it.
//!
//! The parser keeps every link as a full address, so `s.ts` in a playlist
//! that lives at an address of 8000 bytes costs 8000 bytes, once for every
//! segment. Neither the size of the text nor the number of segments bounds
//! that product; this count does.
//!
//! The count is made to err upwards. Memory really used stays below twice
//! the count (a string that grew while it was put together may hold twice
//! its length) plus a fixed amount for every segment, which
//! [`Limits::max_segments`](crate::Limits::max_segments) bounds.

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

/// Counted for each tag that is kept, beside its link and its text: half of
/// what the parser's largest such value takes.
const TAG_COST: u64 = 128;
/// Counted for each attribute of the longest attribute list. The parser
/// holds one list at a time.
const ATTRIBUTE_COST: u64 = 64;
/// Counted for each entry of a `CODECS` list: a string of its own, however
/// short.
const CODEC_COST: u64 = 48;

/// The bytes of `text` and of every link in it, each written out against an
/// address of `address` bytes.
///
/// Every link is taken for a relative one. A full link is counted too high
/// by the length of the address, which costs nothing but precision.
pub(crate) fn resolved_bytes(text: &str, address: usize) -> u64 {
    let address = address as u64;
    let mut count = text.len() as u64;
    let mut longest_list: u64 = 0;
    // For segments that are a part of a file, the parser also keeps the set
    // of files. Parts of the same file mostly follow each other, and then
    // the set holds that link once.
    let mut is_part = false;
    let mut last_file = None;

    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        let Some(tag) = line.strip_prefix('#') else {
            let link = address.saturating_add(written_out(line));
            count = count.saturating_add(link);
            if std::mem::take(&mut is_part) && last_file != Some(line) {
                count = count.saturating_add(link);
                last_file = Some(line);
            }
            continue;
        };
        let name = tag.split(':').next().unwrap_or(tag).trim_end();
        if name == "EXT-X-BYTERANGE" {
            is_part = true;
            continue;
        }
        let has_link = LINK_TAGS.contains(&name);
        if has_link {
            count = count
                .saturating_add(address)
                .saturating_add(written_out(tag))
                .saturating_add(TAG_COST);
        }
        if has_link || name == "EXT-X-STREAM-INF" {
            longest_list = longest_list.max(occurrences(tag, b'=') * ATTRIBUTE_COST);
        }
        if name.ends_with("STREAM-INF") {
            count = count.saturating_add(occurrences(tag, b',') * CODEC_COST);
        }
    }
    count.saturating_add(longest_list)
}

/// The most bytes `link` can have as part of a full address, where a
/// character that is not plain becomes `%XX` for each of its bytes.
fn written_out(link: &str) -> u64 {
    // In front of an `@` stands a user name, where even `=` and `:` are
    // not plain.
    let strict = link.contains('@');
    let plain =
        |byte: u8| byte.is_ascii_alphanumeric() || (!strict && b"-._~/?=&%:,;+#".contains(&byte));
    link.bytes()
        .map(|byte| if plain(byte) { 1 } else { 3 })
        .sum()
}

fn occurrences(text: &str, wanted: u8) -> u64 {
    text.bytes().filter(|byte| *byte == wanted).count() as u64
}

#[cfg(test)]
mod tests {
    use allmedia_hls::{Playlist, parse};
    use url::Url;

    use super::*;

    const ADDRESS: &str = "https://media.example/show/720p/index.m3u8";

    #[test]
    fn a_segment_line_counts_as_the_address_and_itself() {
        let text = "#EXTM3U\n#EXTINF:4,\nseg-0.ts\n\n#EXTINF:4,\n  seg-1.ts\r\n# note\n";
        assert_eq!(
            resolved_bytes(text, 1000),
            text.len() as u64 + 2 * (1000 + 8)
        );
        // Nothing in it is a link.
        let text = "#EXTM3U\n#EXTINF:4,a title\n#EXT-X-ENDLIST\n#seg-0.ts\n";
        assert_eq!(resolved_bytes(text, 1000), text.len() as u64);
        assert_eq!(resolved_bytes("", 1000), 0);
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
            let text = format!("#{tag}\n");
            let count = resolved_bytes(&text, 100_000);
            assert!(count > 100_000, "{tag}: {count}");
            assert!(count < 101_000, "{tag}: {count}");
        }
        assert!(resolved_bytes("#EXT-X-STREAM-INF:BANDWIDTH=1\n", 100_000) < 1000);
    }

    #[test]
    fn parts_of_one_file_count_its_link_once_more_and_other_files_each_twice() {
        let part = |file: &str| format!("#EXTINF:4,\n#EXT-X-BYTERANGE:10@0\n{file}\n");
        let same = part("a.ts") + &part("a.ts") + &part("a.ts");
        assert_eq!(
            resolved_bytes(&same, 1000),
            same.len() as u64 + (3 + 1) * 1004
        );
        let other = part("a.ts") + &part("b.ts") + &part("c.ts");
        assert_eq!(
            resolved_bytes(&other, 1000),
            other.len() as u64 + (3 + 3) * 1004
        );
    }

    #[test]
    fn many_attributes_and_codecs_on_one_line_count() {
        let list = format!("#EXT-X-MAP:URI=\"a\",{}\n", "A=1,".repeat(10_000));
        assert!(resolved_bytes(&list, 10) > 10_000 * ATTRIBUTE_COST);
        let codecs = format!("#EXT-X-STREAM-INF:CODECS=\"{}\"\n", "a,".repeat(10_000));
        assert!(resolved_bytes(&codecs, 10) > 10_000 * CODEC_COST);
    }

    /// No link comes out of the parser longer than it was counted.
    #[test]
    fn a_link_is_never_longer_than_its_count() {
        let base = Url::parse(ADDRESS).expect("a url");
        for link in [
            "seg-0.ts",
            "seg 0.ts?a=b c",
            "\u{fc}ber/\u{4e00}\u{4e8c}.ts?\u{430}=\u{430}#\u{fc}",
            "\"'^|`{}<>[]\\x?\"'^|`{}<>[]\\#\"'^|`{}<>[]\\",
            "//\u{fc}.\u{fc}.\u{fc}.\u{fc}.\u{fc}.example/a",
            "//=:=:=:=:=:=:=:=:=@h/a",
            "https://cdn.example/x/seg-1.ts",
            "../../a.ts",
            "?a",
            "\u{fffd}\u{fffd}\u{fffd}",
        ] {
            let text = format!("#EXTM3U\n#EXTINF:4,\n{link}\n#EXT-X-ENDLIST\n");
            let Ok(Playlist::Media(media)) = parse(&text, &base) else {
                panic!("expected a media playlist for {link}");
            };
            let real = media.segments[0].uri.as_str().len() as u64;
            let counted = ADDRESS.len() as u64 + written_out(link);
            assert!(real <= counted, "{link}: {real} of {counted}");
        }
    }
}
