//! The limits that keep a hostile or broken playlist small.

#![allow(clippy::unwrap_used)]

use allmedia_hls::{HlsError, Limits, Playlist, parse, parse_with};
use url::Url;

fn base() -> Url {
    Url::parse("https://media.test/a/index.m3u8").unwrap()
}

fn media_with(segments: usize) -> String {
    let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n");
    for index in 0..segments {
        text.push_str(&format!("#EXTINF:2,\ns{index}.ts\n"));
    }
    text
}

fn master_with(variants: usize, renditions: usize) -> String {
    let mut text = String::from("#EXTM3U\n");
    for index in 0..renditions {
        text.push_str(&format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"{index}\"\n"
        ));
    }
    for index in 0..variants {
        text.push_str(&format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={index}\nv{index}.m3u8\n"
        ));
    }
    text
}

#[test]
fn the_defaults() {
    let limits = Limits::default();
    assert_eq!(limits.max_segments, 100_000);
    assert_eq!(limits.max_entries, 10_000);
    assert_eq!(Limits::MAX_KEYS_PER_SEGMENT, 8);
}

#[test]
fn a_media_playlist_at_the_default_limit_is_read_and_one_more_is_refused() {
    let limit = Limits::default().max_segments;
    let Ok(Playlist::Media(media)) = parse(&media_with(limit), &base()) else {
        panic!("expected a media playlist");
    };
    assert_eq!(media.segments.len(), limit);
    assert_eq!(media.segments[limit - 1].sequence, 99_999);

    assert_eq!(
        parse(&media_with(limit + 1), &base()),
        Err(HlsError::TooManySegments { limit })
    );
}

#[test]
fn the_segment_limit_is_the_callers_to_set() {
    let small = Limits {
        max_segments: 3,
        ..Limits::default()
    };
    assert!(parse_with(&media_with(3), &base(), &small).is_ok());
    assert_eq!(
        parse_with(&media_with(4), &base(), &small),
        Err(HlsError::TooManySegments { limit: 3 })
    );

    let large = Limits {
        max_segments: 150_000,
        ..Limits::default()
    };
    let Ok(Playlist::Media(media)) = parse_with(&media_with(120_000), &base(), &large) else {
        panic!("expected a media playlist");
    };
    assert_eq!(media.segments.len(), 120_000);

    let none = Limits {
        max_segments: 0,
        ..Limits::default()
    };
    assert!(parse_with(&media_with(0), &base(), &none).is_ok());
    assert_eq!(
        parse_with(&media_with(1), &base(), &none),
        Err(HlsError::TooManySegments { limit: 0 })
    );
}

#[test]
fn a_master_playlist_counts_all_its_entries_together() {
    let limits = Limits {
        max_entries: 5,
        ..Limits::default()
    };
    assert!(parse_with(&master_with(5, 0), &base(), &limits).is_ok());
    assert!(parse_with(&master_with(2, 3), &base(), &limits).is_ok());
    let refused = Err(HlsError::TooManyEntries { limit: 5 });
    assert_eq!(parse_with(&master_with(6, 0), &base(), &limits), refused);
    assert_eq!(parse_with(&master_with(3, 3), &base(), &limits), refused);
    assert_eq!(parse_with(&master_with(0, 6), &base(), &limits), refused);

    let mut keys = master_with(2, 2);
    keys.push_str("#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k1\"\n");
    assert!(parse_with(&keys, &base(), &limits).is_ok());
    keys.push_str("#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI=\"i.m3u8\"\n");
    assert_eq!(parse_with(&keys, &base(), &limits), refused);
}

#[test]
fn the_default_entry_limit() {
    let limit = Limits::default().max_entries;
    assert!(parse(&master_with(limit, 0), &base()).is_ok());
    assert_eq!(
        parse(&master_with(limit, 1), &base()),
        Err(HlsError::TooManyEntries { limit })
    );
}

#[test]
fn a_number_in_the_text_never_sizes_anything() {
    // Tags that claim far more than the text holds cost nothing.
    let text = "#EXTM3U\n\
        #EXT-X-VERSION:4294967295\n\
        #EXT-X-TARGETDURATION:18446744073709551615\n\
        #EXT-X-MEDIA-SEQUENCE:18446744073709551000\n\
        #EXT-X-DISCONTINUITY-SEQUENCE:18446744073709551000\n\
        #EXTINF:179769313486231570000000000000000000000.0,\n\
        #EXT-X-BYTERANGE:18446744073709551615@0\n\
        a.ts\n";
    let Ok(Playlist::Media(media)) = parse(text, &base()) else {
        panic!("expected a media playlist");
    };
    assert_eq!(media.version, Some(u32::MAX));
    assert_eq!(media.target_duration, Some(u64::MAX));
    assert_eq!(media.segments.len(), 1);
    assert!(media.segments.capacity() < 64);
    assert_eq!(media.segments[0].byte_range.unwrap().length, u64::MAX);
    assert!(media.total_duration().is_finite());
}
