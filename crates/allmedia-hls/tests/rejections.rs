//! Everything the parser refuses, each with the line it points at.

#![allow(clippy::unwrap_used)]

use allmedia_hls::{HlsError, Playlist, parse};
use url::Url;

fn read(text: &str) -> Result<Playlist, HlsError> {
    parse(
        text,
        &Url::parse("https://media.test/a/b/index.m3u8").unwrap(),
    )
}

fn refused(text: &str) -> HlsError {
    match read(text) {
        Err(error) => error,
        Ok(playlist) => panic!("expected a refusal, got {playlist:?}"),
    }
}

fn invalid(line: usize, tag: &'static str, reason: &'static str) -> HlsError {
    HlsError::InvalidTag { line, tag, reason }
}

/// A link no URL can be made of: an address in brackets that never closes.
const BAD_LINK: &str = "https://[::1/segment.ts";

#[test]
fn text_without_the_header() {
    for text in [
        "",
        " \n\t\n",
        "#EXTINF:4,\na.ts\n",
        "a.ts\n#EXTM3U\n",
        "#extm3u\n#EXTINF:4,\na.ts\n",
        "#EXTM3U8\n#EXTINF:4,\na.ts\n",
        "<html><body>403 Forbidden</body></html>",
        "{\"error\":\"not found\"}",
        "\u{feff}\u{feff}#EXTM3U\n#EXTINF:4,\na.ts\n",
    ] {
        assert_eq!(refused(text), HlsError::MissingHeader, "{text:?}");
    }
}

#[test]
fn a_header_and_nothing_telling() {
    assert_eq!(refused("#EXTM3U"), HlsError::Empty);
    assert_eq!(
        refused("#EXTM3U\n\n# only a comment\n#EXT-X-VERSION:3\n"),
        HlsError::Empty
    );
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-START:TIME-OFFSET=0\n"),
        HlsError::Empty
    );
}

#[test]
fn master_and_media_tags_in_one_playlist() {
    let master_first = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n#EXTINF:4,\na.ts\n";
    assert_eq!(refused(master_first), HlsError::MixedPlaylist { line: 4 });

    let media_first = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\na.ts\n\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n";
    assert_eq!(refused(media_first), HlsError::MixedPlaylist { line: 6 });

    for (media_tag, master_tag) in [
        (
            "#EXT-X-ENDLIST",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"A\"",
        ),
        (
            "#EXT-X-KEY:METHOD=NONE",
            "#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k\"",
        ),
        (
            "#EXT-X-MAP:URI=\"i.mp4\"",
            "#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI=\"i.m3u8\"",
        ),
        (
            "#EXT-X-MEDIA-SEQUENCE:1",
            "#EXT-X-SESSION-DATA:DATA-ID=\"x\",VALUE=\"y\"",
        ),
        ("#EXT-X-DISCONTINUITY", "#EXT-X-STREAM-INF:BANDWIDTH=1"),
    ] {
        let text = format!("#EXTM3U\n{media_tag}\n{master_tag}\n");
        assert_eq!(
            refused(&text),
            HlsError::MixedPlaylist { line: 3 },
            "{text}"
        );
        let text = format!("#EXTM3U\n{master_tag}\n{media_tag}\n");
        assert_eq!(
            refused(&text),
            HlsError::MixedPlaylist { line: 3 },
            "{text}"
        );
    }
}

#[test]
fn an_extinf_whose_duration_is_not_a_number_of_seconds() {
    let reason = "the duration is not a number of seconds";
    for duration in [
        "", "ten", "-4", "-0.5", "inf", "NaN", "1e3", "4.0.0", "0x10", "4 s", "+4",
    ] {
        let text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:{duration},title\na.ts\n");
        assert_eq!(refused(&text), invalid(3, "EXTINF", reason), "{duration:?}");
    }
    assert_eq!(
        refused("#EXTM3U\n#EXTINF\na.ts\n"),
        invalid(2, "EXTINF", reason)
    );
    let endless = format!("#EXTM3U\n#EXTINF:{},\na.ts\n", "9".repeat(2_000));
    assert_eq!(
        refused(&endless),
        invalid(2, "EXTINF", reason),
        "too large for a float"
    );
}

#[test]
fn a_byte_range_that_cannot_be_read() {
    let reason = "expected length[@offset] in whole numbers";
    for range in [
        "", "@", "100@", "@100", "abc", "1.5@0", "-5@0", "10@-1", "10@0@0", "0x10@0",
    ] {
        let text = format!("#EXTM3U\n#EXTINF:4,\n#EXT-X-BYTERANGE:{range}\na.ts\n");
        assert_eq!(
            refused(&text),
            invalid(3, "EXT-X-BYTERANGE", reason),
            "{range:?}"
        );
    }
    let huge = "#EXTM3U\n#EXTINF:4,\n#EXT-X-BYTERANGE:99999999999999999999@0\na.ts\n";
    assert_eq!(refused(huge), invalid(3, "EXT-X-BYTERANGE", reason));
}

#[test]
fn a_byte_range_that_ends_past_64_bits() {
    let reason = "the range ends past what 64 bits can count";
    let written = "#EXTM3U\n#EXTINF:4,\n#EXT-X-BYTERANGE:2@18446744073709551615\na.ts\n";
    assert_eq!(refused(written), invalid(3, "EXT-X-BYTERANGE", reason));

    // The second range has no offset and would start where the first ends.
    let carried = "#EXTM3U\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:10@18446744073709551600\na.ts\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:10\na.ts\n";
    assert_eq!(refused(carried), invalid(6, "EXT-X-BYTERANGE", reason));
}

#[test]
fn a_byte_range_with_no_offset_after_another_file_came_between() {
    let reason = "no offset, and the last range of the same file is not the segment before";
    // A range of a.ts, a whole other file, then a.ts again with no offset.
    // Byte 0 would repeat the first segment's bytes.
    let interleaved = "#EXTM3U\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:100@0\na.ts\n\
        #EXTINF:4,\nad.ts\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:100\na.ts\n";
    assert_eq!(refused(interleaved), invalid(8, "EXT-X-BYTERANGE", reason));

    // The same with a range of the other file between.
    let ranges_between = "#EXTM3U\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:100@0\na.ts\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:50@0\nad.ts\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:50\nad.ts\n\
        #EXT-X-BYTERANGE:100\n#EXTINF:4,\na.ts\n";
    assert_eq!(
        refused(ranges_between),
        invalid(11, "EXT-X-BYTERANGE", reason)
    );

    // The segment before is the same file, but all of it.
    let whole_between = "#EXTM3U\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:100@0\na.ts\n\
        #EXTINF:4,\na.ts\n\
        #EXTINF:4,\n#EXT-X-BYTERANGE:100\na.ts\n";
    assert_eq!(
        refused(whole_between),
        invalid(8, "EXT-X-BYTERANGE", reason)
    );

    // With the offset written there is nothing to guess.
    assert!(read(&interleaved.replace(":100\na.ts", ":100@100\na.ts")).is_ok());
}

#[test]
fn a_map_that_cannot_be_used() {
    let tag = "EXT-X-MAP";
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-MAP\n"),
        invalid(2, tag, "URI is missing")
    );
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-MAP:URI=\"\"\n"),
        invalid(2, tag, "URI is missing")
    );
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-MAP:BYTERANGE=\"10@0\"\n"),
        invalid(2, tag, "URI is missing")
    );
    for range in ["", "ten", "10@", "@5", "1.5@0"] {
        let text = format!("#EXTM3U\n\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"{range}\"\n");
        assert_eq!(
            refused(&text),
            invalid(3, tag, "BYTERANGE is not length[@offset] in whole numbers"),
            "{range:?}"
        );
    }
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"5@18446744073709551615\"\n"),
        invalid(2, tag, "the range ends past what 64 bits can count")
    );
}

#[test]
fn a_map_under_an_aes_128_key_that_has_no_iv() {
    let reason = "the AES-128 key that applies to it has no IV";
    let key = "#EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\"";
    let map = "#EXT-X-MAP:URI=\"init.mp4\"";
    let text = format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:5\n{key}\n{map}\n#EXTINF:4,\na.m4s\n");
    assert_eq!(refused(&text), invalid(4, "EXT-X-MAP", reason));

    // The key came earlier and segments have used it since.
    let text = format!("#EXTM3U\n{key}\n#EXTINF:4,\na.ts\n#EXT-X-DISCONTINUITY\n{map}\n");
    assert_eq!(refused(&text), invalid(6, "EXT-X-MAP", reason));

    // With the IV written, with the map first, after METHOD=NONE, and under
    // a key that is DRM anyway, the same lines are read.
    for text in [
        format!("#EXTM3U\n{key},IV=0x1\n{map}\n#EXTINF:4,\na.m4s\n"),
        format!("#EXTM3U\n{map}\n{key}\n#EXTINF:4,\na.m4s\n"),
        format!("#EXTM3U\n{key}\n#EXT-X-KEY:METHOD=NONE\n{map}\n#EXTINF:4,\na.m4s\n"),
        format!("#EXTM3U\n{key},KEYFORMAT=\"com.widevine\"\n{map}\n#EXTINF:4,\na.m4s\n"),
        format!(
            "#EXTM3U\n{key}\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://v/a\",\
             KEYFORMAT=\"com.apple.streamingkeydelivery\"\n{map}\n#EXTINF:4,\na.m4s\n"
        ),
    ] {
        assert!(read(&text).is_ok(), "{text}");
    }
}

#[test]
fn a_key_that_cannot_be_used() {
    let tag = "EXT-X-KEY";
    let with = |attributes: &str| {
        format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-KEY:{attributes}\n#EXTINF:4,\na.ts\n")
    };
    assert_eq!(refused(&with("")), invalid(3, tag, "METHOD is missing"));
    assert_eq!(
        refused(&with("URI=\"k\"")),
        invalid(3, tag, "METHOD is missing")
    );
    assert_eq!(
        refused(&with("METHOD=AES-128")),
        invalid(3, tag, "an AES-128 key needs a URI")
    );
    assert_eq!(
        refused(&with("METHOD=AES-128,URI=\"\"")),
        invalid(3, tag, "an AES-128 key needs a URI")
    );
    for iv in [
        "0x",
        "1234",
        "0xXYZ",
        "0x0123456789abcdef0123456789abcdef0",
        "yes",
    ] {
        assert_eq!(
            refused(&with(&format!("METHOD=AES-128,URI=\"k\",IV={iv}"))),
            invalid(3, tag, "IV is not a 128-bit hexadecimal number"),
            "{iv}"
        );
    }
}

#[test]
fn more_key_formats_at_once_than_any_stream_has() {
    let mut text = String::from("#EXTM3U\n");
    for index in 0..8 {
        text.push_str(&format!(
            "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"https://keys.test/{index}\",KEYFORMAT=\"com.example.system-{index}\"\n"
        ));
    }
    assert!(
        read(&format!("{text}#EXTINF:4,\na.ts\n")).is_ok(),
        "eight are allowed"
    );

    text.push_str("#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"https://keys.test/8\",KEYFORMAT=\"com.example.system-8\"\n");
    assert_eq!(
        refused(&text),
        invalid(10, "EXT-X-KEY", "too many key formats apply at once")
    );
}

#[test]
fn a_session_key_that_cannot_be_used() {
    let tag = "EXT-X-SESSION-KEY";
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-SESSION-KEY:URI=\"k\"\n"),
        invalid(2, tag, "METHOD is missing")
    );
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128\n"),
        invalid(2, tag, "an AES-128 key needs a URI")
    );
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k\",IV=0xNO\n"),
        invalid(2, tag, "IV is not a 128-bit hexadecimal number")
    );
}

#[test]
fn sequence_numbers_that_cannot_be_read() {
    let reason = "not a whole number that fits 64 bits";
    for number in ["", "first", "-1", "1.0", "18446744073709551616", "0x10"] {
        let text = format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{number}\n#EXTINF:4,\na.ts\n");
        assert_eq!(
            refused(&text),
            invalid(2, "EXT-X-MEDIA-SEQUENCE", reason),
            "{number:?}"
        );
        let text = format!("#EXTM3U\n\n\n#EXT-X-DISCONTINUITY-SEQUENCE:{number}\n");
        assert_eq!(
            refused(&text),
            invalid(4, "EXT-X-DISCONTINUITY-SEQUENCE", reason),
            "{number:?}"
        );
    }
}

#[test]
fn sequence_numbers_that_run_past_64_bits() {
    let reason = "the sequence numbers run past what 64 bits can count";
    let text =
        "#EXTM3U\n#EXTINF:4,\na.ts\n#EXTINF:4,\nb.ts\n#EXT-X-MEDIA-SEQUENCE:18446744073709551615\n";
    assert_eq!(refused(text), invalid(6, "EXT-X-MEDIA-SEQUENCE", reason));

    let text = "#EXTM3U\n#EXT-X-DISCONTINUITY-SEQUENCE:18446744073709551615\n\
        #EXT-X-DISCONTINUITY\n#EXTINF:4,\na.ts\n";
    assert_eq!(
        refused(text),
        invalid(2, "EXT-X-DISCONTINUITY-SEQUENCE", reason)
    );
}

#[test]
fn an_i_frame_variant_without_a_link() {
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=86000\n"),
        invalid(2, "EXT-X-I-FRAME-STREAM-INF", "URI is missing")
    );
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=86000,URI=\"\"\n"),
        invalid(2, "EXT-X-I-FRAME-STREAM-INF", "URI is missing")
    );
}

#[test]
fn a_rendition_without_its_type_or_group() {
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-MEDIA:GROUP-ID=\"a\",NAME=\"English\"\n"),
        invalid(2, "EXT-X-MEDIA", "TYPE is missing")
    );
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,NAME=\"English\"\n"),
        invalid(2, "EXT-X-MEDIA", "GROUP-ID is missing")
    );
    assert_eq!(
        refused("#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"\"\n"),
        invalid(2, "EXT-X-MEDIA", "GROUP-ID is missing")
    );
}

#[test]
fn a_link_no_tag_introduces() {
    // Before anything says what kind of playlist this is.
    assert_eq!(
        refused("#EXTM3U\na.ts\n"),
        HlsError::UnexpectedUri { line: 2 }
    );
    // In a media playlist: a second link after one EXTINF.
    let text = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\na.ts\nb.ts\n";
    assert_eq!(refused(text), HlsError::UnexpectedUri { line: 5 });
    // In a media playlist: other tags, but no EXTINF.
    let text = "#EXTM3U\n#EXT-X-BYTERANGE:10@0\n#EXT-X-DISCONTINUITY\na.ts\n";
    assert_eq!(refused(text), HlsError::UnexpectedUri { line: 4 });
    // In a master playlist: a second link after one EXT-X-STREAM-INF.
    let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\nw.m3u8\n";
    assert_eq!(refused(text), HlsError::UnexpectedUri { line: 4 });
    // In a master playlist: no EXT-X-STREAM-INF at all.
    let text = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"A\"\n\nv.m3u8\n";
    assert_eq!(refused(text), HlsError::UnexpectedUri { line: 4 });
}

#[test]
fn a_tag_that_announces_a_link_and_gets_none() {
    let variant = "EXT-X-STREAM-INF";
    // The playlist ends.
    let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2\n";
    assert_eq!(
        refused(text),
        HlsError::MissingUri {
            line: 4,
            tag: variant
        }
    );
    // Another variant starts first.
    let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n#EXT-X-STREAM-INF:BANDWIDTH=2\nv.m3u8\n";
    assert_eq!(
        refused(text),
        HlsError::MissingUri {
            line: 2,
            tag: variant
        }
    );
    // A media playlist cut off after an EXTINF.
    let text = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\na.ts\n#EXTINF:4,\n";
    assert_eq!(
        refused(text),
        HlsError::MissingUri {
            line: 5,
            tag: "EXTINF"
        }
    );
    let text = "#EXTM3U\n#EXTINF:4,\n#EXT-X-ENDLIST\n";
    assert_eq!(
        refused(text),
        HlsError::MissingUri {
            line: 2,
            tag: "EXTINF"
        }
    );
}

#[test]
fn links_that_cannot_be_resolved() {
    let cases = [
        (format!("#EXTM3U\n#EXTINF:4,\n{BAD_LINK}\n"), 3),
        (
            format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n\n{BAD_LINK}\n"),
            4,
        ),
        (
            format!("#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"{BAD_LINK}\"\n"),
            2,
        ),
        (
            format!("#EXTM3U\n#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI=\"{BAD_LINK}\"\n"),
            2,
        ),
        (format!("#EXTM3U\n#EXT-X-MAP:URI=\"{BAD_LINK}\"\n"), 2),
        (
            format!("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"{BAD_LINK}\"\n"),
            2,
        ),
        (
            format!("#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"{BAD_LINK}\"\n"),
            2,
        ),
    ];
    for (text, line) in cases {
        assert_eq!(refused(&text), HlsError::InvalidUri { line }, "{text}");
    }
}

#[test]
fn a_relative_link_needs_a_base_that_can_carry_one() {
    let base = Url::parse("data:application/vnd.apple.mpegurl,ignored").unwrap();
    let text = "#EXTM3U\n#EXTINF:4,\nsegment.ts\n";
    assert_eq!(parse(text, &base), Err(HlsError::InvalidUri { line: 3 }));
    // A full link still stands on its own.
    let text = "#EXTM3U\n#EXTINF:4,\nhttps://media.test/segment.ts\n";
    assert!(parse(text, &base).is_ok());
}

#[test]
fn the_first_problem_is_the_one_reported() {
    let text = "#EXTM3U\n#EXTINF:oops,\na.ts\n#EXT-X-KEY:METHOD=AES-128\n";
    assert_eq!(
        refused(text),
        invalid(2, "EXTINF", "the duration is not a number of seconds")
    );
}

#[test]
fn every_refusal_reads_as_a_sentence() {
    for text in [
        "",
        "#EXTM3U",
        "#EXTM3U\n#EXT-X-ENDLIST\n#EXT-X-STREAM-INF:BANDWIDTH=1\n",
        "#EXTM3U\n#EXTINF:x,\n",
        "#EXTM3U\na.ts\n",
        "#EXTM3U\n#EXTINF:4,\n",
        "#EXTM3U\n#EXTINF:4,\nhttps://[::1/a.ts\n",
    ] {
        let message = refused(text).to_string();
        assert!(
            message.len() > 10 && !message.contains("Error"),
            "{message}"
        );
    }
}
