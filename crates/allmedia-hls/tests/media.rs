//! Media playlists: playlist-level tags and what each segment carries.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use allmedia_hls::{ByteRange, MediaPlaylist, Playlist, PlaylistType, Protection, parse};
use url::Url;

const VOD: &str = include_str!("playlists/vod.m3u8");
const LIVE: &str = include_str!("playlists/live.m3u8");
const BASE: &str = "https://media.test/vod/show-42/720p/index.m3u8?token=abc";

fn media_at(text: &str, base: &str) -> MediaPlaylist {
    match parse(text, &Url::parse(base).unwrap()) {
        Ok(Playlist::Media(media)) => media,
        other => panic!("expected a media playlist, got {other:?}"),
    }
}

fn media(text: &str) -> MediaPlaylist {
    media_at(text, BASE)
}

fn links(media: &MediaPlaylist) -> Vec<&str> {
    media
        .segments
        .iter()
        .map(|segment| segment.uri.as_str())
        .collect()
}

fn ranges(media: &MediaPlaylist) -> Vec<Option<(u64, u64)>> {
    let pair = |range: ByteRange| (range.length, range.offset);
    media
        .segments
        .iter()
        .map(|segment| segment.byte_range.map(pair))
        .collect()
}

#[test]
fn a_vod_playlist() {
    let media = media(VOD);
    assert_eq!(media.version, Some(3));
    assert_eq!(media.target_duration, Some(6));
    assert_eq!(media.media_sequence, 0);
    assert_eq!(media.discontinuity_sequence, 0);
    assert_eq!(media.playlist_type, Some(PlaylistType::Vod));
    assert!(media.independent_segments);
    assert!(!media.i_frames_only);
    assert!(media.ended);
    assert!(!media.is_live());
    assert_eq!(media.protection(), Protection::Clear);
    assert_eq!(media.segments.len(), 4);
}

#[test]
fn each_segment_has_its_duration_link_and_sequence_number() {
    let media = media(VOD);
    let durations: Vec<f64> = media
        .segments
        .iter()
        .map(|segment| segment.duration)
        .collect();
    assert_eq!(durations, [6.0, 5.88, 6.0, 2.5]);
    assert_eq!(
        links(&media),
        [
            "https://media.test/vod/show-42/720p/segment-000.ts",
            "https://media.test/vod/show-42/720p/segment-001.ts?part=1&sig=a%2Fb",
            "https://media.test/vod/show-42/720p/segment-002.ts",
            "https://cdn-b.media.test/show-42/720p/segment-003.ts",
        ]
    );
    let numbers: Vec<u64> = media
        .segments
        .iter()
        .map(|segment| segment.sequence)
        .collect();
    assert_eq!(numbers, [0, 1, 2, 3]);
    for segment in &media.segments {
        assert_eq!(segment.byte_range, None);
        assert_eq!(segment.map, None);
        assert!(segment.keys.is_empty());
        assert!(!segment.discontinuity);
        assert_eq!(segment.discontinuity_sequence, 0);
        assert_eq!(segment.program_date_time, None);
        assert_eq!(segment.protection(), Protection::Clear);
        assert_eq!(segment.aes128(), None);
    }
}

#[test]
fn a_title_keeps_its_commas_and_an_empty_one_is_absent() {
    let media = media(VOD);
    assert_eq!(
        media.segments[0].title.as_deref(),
        Some("Opening titles, part one")
    );
    assert_eq!(
        media.segments[1].title, None,
        "a comma and nothing after it"
    );
    assert_eq!(media.segments[3].title, None, "no comma at all");
}

#[test]
fn a_tab_after_the_comma_is_not_a_title() {
    // Some packagers end every EXTINF with a comma and a tab.
    let media = media("#EXTM3U\n#EXTINF:6.00000,\t\nmain.mp4\n");
    assert_eq!(media.segments[0].duration, 6.0);
    assert_eq!(media.segments[0].title, None);
}

#[test]
fn links_with_spaces_and_letters_outside_ascii_are_escaped() {
    let media =
        media("#EXTM3U\n#EXTINF:2,\nmy clip é.ts?name=a b\n#EXTINF:2,\nalready%20escaped.ts\n");
    assert_eq!(
        links(&media),
        [
            "https://media.test/vod/show-42/720p/my%20clip%20%C3%A9.ts?name=a%20b",
            "https://media.test/vod/show-42/720p/already%20escaped.ts",
        ]
    );
}

#[test]
fn total_duration_is_the_sum_of_the_segments() {
    let total = media(VOD).total_duration();
    assert!((total - 20.38).abs() < 1e-9, "{total}");
}

#[test]
fn a_playlist_with_no_segments_lasts_zero_seconds_not_minus_zero() {
    let total = media("#EXTM3U\n#EXT-X-TARGETDURATION:4\n").total_duration();
    assert_eq!(total, 0.0);
    // 0.0 and -0.0 compare equal and print differently.
    assert!(total.is_sign_positive(), "{total}");
    assert_eq!(format!("{total:.3}"), "0.000");
}

#[test]
fn sound_without_a_container_is_known_by_the_names_of_its_segments() {
    use allmedia_hls::PackedAudio::{Aac, Ac3, Eac3, Mp3};
    let of = |names: &[&str]| {
        let segments = names.iter().map(|name| format!("#EXTINF:4,\n{name}\n"));
        let text = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n{}",
            segments.collect::<String>()
        );
        media(&text).packed_audio()
    };
    for (names, sound) in [
        (&["a/0.aac", "a/1.aac"][..], Some(Aac)),
        (&["a.b/0.MP3?of=x.ts"], Some(Mp3)),
        (&["0.ac3"], Some(Ac3)),
        (&["0.ec3"], Some(Eac3)),
        (&["0.ts"], None),
        (&["a.mp3/0?of=x.aac"], None),
        // Not all of them, or not the same.
        (&["0.aac", "1.ts"], None),
        (&["0.aac", "1.mp3"], None),
        (&[], None),
    ] {
        assert_eq!(of(names), sound, "{names:?}");
    }
    // These are in an MP4, whatever their names say.
    let text = "#EXTM3U\n#EXT-X-MAP:URI=\"i.mp4\"\n#EXTINF:4,\n0.aac\n";
    assert_eq!(media(text).packed_audio(), None);
}

#[test]
fn a_live_playlist() {
    let media = media_at(LIVE, "https://live.test/channel-5/720p/live.m3u8");
    assert_eq!(media.target_duration, Some(4));
    assert_eq!(media.media_sequence, 81_532);
    assert_eq!(media.discontinuity_sequence, 7);
    assert_eq!(media.playlist_type, None);
    assert!(!media.ended, "no EXT-X-ENDLIST");
    assert!(media.is_live());

    let numbers: Vec<u64> = media
        .segments
        .iter()
        .map(|segment| segment.sequence)
        .collect();
    assert_eq!(numbers, [81_532, 81_533, 81_534, 81_535]);
    assert_eq!(
        media.segments[2].uri.as_str(),
        "https://live.test/channel-5/720p/break-0001.ts"
    );
    assert!((media.total_duration() - 15.2).abs() < 1e-9);
}

#[test]
fn discontinuities_mark_their_segment_and_count_up() {
    let media = media(LIVE);
    let marks: Vec<bool> = media
        .segments
        .iter()
        .map(|segment| segment.discontinuity)
        .collect();
    assert_eq!(marks, [false, false, true, true]);
    let counts: Vec<u64> = media
        .segments
        .iter()
        .map(|segment| segment.discontinuity_sequence)
        .collect();
    assert_eq!(counts, [7, 7, 8, 9]);
}

#[test]
fn a_date_belongs_to_the_one_segment_after_it_and_is_kept_as_written() {
    let media = media(LIVE);
    let dates: Vec<Option<&str>> = media
        .segments
        .iter()
        .map(|segment| segment.program_date_time.as_deref())
        .collect();
    assert_eq!(
        dates,
        [
            Some("2026-12-01T18:30:00.000Z"),
            None,
            Some("2026-12-01T18:30:09.500+00:00"),
            None
        ]
    );
}

#[test]
fn an_event_playlist_that_has_ended() {
    let text = "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST\n";
    let media = media(text);
    assert_eq!(media.playlist_type, Some(PlaylistType::Event));
    assert!(media.ended);
}

#[test]
fn byte_ranges_with_and_without_an_offset() {
    let text = "#EXTM3U\n\
        #EXT-X-VERSION:4\n\
        #EXT-X-TARGETDURATION:10\n\
        #EXT-X-MEDIA-SEQUENCE:10\n\
        #EXTINF:10.0,\n\
        #EXT-X-BYTERANGE:75232@0\n\
        all.ts\n\
        #EXTINF:10.0,\n\
        #EXT-X-BYTERANGE:82112\n\
        all.ts\n\
        #EXT-X-BYTERANGE:69864\n\
        #EXTINF:8.5,\n\
        all.ts\n\
        #EXTINF:10.0,\n\
        #EXT-X-BYTERANGE:1000@500000\n\
        all.ts\n\
        #EXTINF:10.0,\n\
        #EXT-X-BYTERANGE:2000\n\
        other.ts\n\
        #EXTINF:10.0,\n\
        whole.ts\n\
        #EXTINF:10.0,\n\
        #EXT-X-BYTERANGE:300\n\
        whole.ts\n\
        #EXT-X-ENDLIST\n";
    let media = media(text);
    assert_eq!(
        ranges(&media),
        [
            Some((75_232, 0)),
            Some((82_112, 75_232)),  // carries on after the first
            Some((69_864, 157_344)), // and again, with the tags the other way round
            Some((1_000, 500_000)),  // an offset of its own
            Some((2_000, 0)),        // another file: from its top
            None,                    // a whole file
            Some((300, 0)),          // the file before was not a range: from the top
        ]
    );
    assert_eq!(media.segments[1].byte_range.unwrap().end(), 157_344);
    let numbers: Vec<u64> = media
        .segments
        .iter()
        .map(|segment| segment.sequence)
        .collect();
    assert_eq!(numbers, [10, 11, 12, 13, 14, 15, 16]);
}

#[test]
fn a_range_with_no_offset_carries_on_after_one_with_an_offset() {
    let text = "#EXTM3U\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:100@4000\nf.mp4\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:50\nf.mp4\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE: 25 @ 10 \nf.mp4\n";
    assert_eq!(
        ranges(&media(text)),
        [Some((100, 4_000)), Some((50, 4_100)), Some((25, 10))]
    );
}

#[test]
fn a_range_with_no_offset_starts_at_the_top_only_in_a_file_no_range_was_taken_from() {
    // Other files come between, but neither range has one of its own file
    // before it.
    let text = "#EXTM3U\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:100\na.ts\n\
        #EXTINF:1,\nb.ts\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:70\nb.ts\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:30\nb.ts\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:100\na.ts?part=2\n";
    assert_eq!(
        ranges(&media(text)),
        [
            Some((100, 0)),
            None,
            Some((70, 0)),
            Some((30, 70)),
            Some((100, 0)), // the query makes it another file
        ]
    );
}

#[test]
fn a_file_may_be_come_back_to_when_the_offset_is_written() {
    let text = "#EXTM3U\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:100@0\na.ts\n\
        #EXTINF:1,\nad.ts\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:100@100\na.ts\n\
        #EXTINF:1,\n#EXT-X-BYTERANGE:100\na.ts\n";
    assert_eq!(
        ranges(&media(text)),
        [Some((100, 0)), None, Some((100, 100)), Some((100, 200))]
    );
}

#[test]
fn a_map_applies_to_the_segments_after_it_until_the_next_one() {
    let text = "#EXTM3U\n\
        #EXT-X-VERSION:7\n\
        #EXT-X-TARGETDURATION:4\n\
        #EXTINF:4,\n\
        intro.ts\n\
        #EXT-X-MAP:URI=\"init/video-a.mp4?v=2\"\n\
        #EXTINF:4,\n\
        a-1.m4s\n\
        #EXTINF:4,\n\
        a-2.m4s\n\
        #EXT-X-DISCONTINUITY\n\
        #EXT-X-MAP:URI=\"/packed/all.mp4\",BYTERANGE=\"812@0\"\n\
        #EXTINF:4,\n\
        #EXT-X-BYTERANGE:40000@812\n\
        /packed/all.mp4\n\
        #EXTINF:4,\n\
        #EXT-X-BYTERANGE:38000\n\
        /packed/all.mp4\n\
        #EXT-X-ENDLIST\n";
    let media = media(text);
    let maps: Vec<Option<&str>> = media
        .segments
        .iter()
        .map(|segment| segment.map.as_ref().map(|map| map.uri.as_str()))
        .collect();
    assert_eq!(
        maps,
        [
            None, // the map comes after this segment
            Some("https://media.test/vod/show-42/720p/init/video-a.mp4?v=2"),
            Some("https://media.test/vod/show-42/720p/init/video-a.mp4?v=2"),
            Some("https://media.test/packed/all.mp4"),
            Some("https://media.test/packed/all.mp4"),
        ]
    );

    let first = media.segments[1].map.as_ref().unwrap();
    assert_eq!(first.byte_range, None, "the whole file");
    assert!(
        Arc::ptr_eq(first, media.segments[2].map.as_ref().unwrap()),
        "shared, not copied"
    );

    let second = media.segments[3].map.as_ref().unwrap();
    assert_eq!(
        second.byte_range,
        Some(ByteRange {
            length: 812,
            offset: 0
        })
    );
    assert_eq!(
        ranges(&media)[3..],
        [Some((40_000, 812)), Some((38_000, 40_812))]
    );
}

#[test]
fn a_map_range_with_no_offset_starts_at_the_top() {
    let text = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720\"\n#EXTINF:2,\ns.m4s\n";
    let media = media(text);
    let map = media.segments[0].map.as_ref().unwrap();
    assert_eq!(
        map.byte_range,
        Some(ByteRange {
            length: 720,
            offset: 0
        })
    );
    assert_eq!(
        map.uri.as_str(),
        "https://media.test/vod/show-42/720p/init.mp4"
    );
}

#[test]
fn a_map_no_segment_follows_changes_nothing() {
    let text = "#EXTM3U\n#EXTINF:2,\na.ts\n#EXT-X-MAP:URI=\"late.mp4\"\n";
    assert_eq!(media(text).segments[0].map, None);
}

#[test]
fn tags_may_come_in_any_order_before_the_link() {
    let tidy = "#EXTM3U\n\
        #EXT-X-TARGETDURATION:5\n\
        #EXT-X-MEDIA-SEQUENCE:40\n\
        #EXT-X-DISCONTINUITY\n\
        #EXT-X-PROGRAM-DATE-TIME:2026-12-02T08:00:00Z\n\
        #EXT-X-BYTERANGE:10@20\n\
        #EXTINF:5,one\n\
        a.ts\n\
        #EXTINF:5,two\n\
        b.ts\n\
        #EXT-X-ENDLIST\n";
    let untidy = "#EXTM3U\n\
        #EXT-X-ENDLIST\n\
        #EXTINF:5,one\n\
        #EXT-X-BYTERANGE:10@20\n\
        \n\
        # a comment in the middle\n\
        #EXT-X-PROGRAM-DATE-TIME:2026-12-02T08:00:00Z\n\
        #EXT-X-DISCONTINUITY\n\
        #EXT-X-SOMETHING-NEW:YES\n\
        a.ts\n\
        #EXT-X-MEDIA-SEQUENCE:40\n\
        #EXTINF:5,two\n\
        b.ts\n\
        #EXT-X-TARGETDURATION:5\n";
    let tidy = media(tidy);
    assert_eq!(media(untidy), tidy);
    assert_eq!(
        tidy.segments[0].sequence, 40,
        "numbered from a tag that came late"
    );
    assert_eq!(tidy.segments[1].sequence, 41);
    assert!(tidy.ended);
}

#[test]
fn crlf_a_byte_order_mark_and_stray_spaces_change_nothing() {
    let plain = media(LIVE);
    let crlf = LIVE.replace('\n', "\r\n");
    assert_eq!(media(&crlf), plain);
    assert_eq!(media(&format!("\u{feff}{crlf}")), plain);
    let padded: String = LIVE
        .lines()
        .map(|line| format!(" \t{line}  \n\n"))
        .collect();
    assert_eq!(media(&padded), plain);
}

#[test]
fn the_last_of_two_extinf_counts() {
    let media = media("#EXTM3U\n#EXTINF:1,first\n#EXTINF:2,second\na.ts\n");
    assert_eq!(media.segments.len(), 1);
    assert_eq!(media.segments[0].duration, 2.0);
    assert_eq!(media.segments[0].title.as_deref(), Some("second"));
}

#[test]
fn descriptive_tags_that_cannot_be_read_are_left_out() {
    let text = "#EXTM3U\n\
        #EXT-X-TARGETDURATION:soon\n\
        #EXT-X-PLAYLIST-TYPE:PODCAST\n\
        #EXT-X-PROGRAM-DATE-TIME:\n\
        #EXTINF:3,\n\
        a.ts\n";
    let media = media(text);
    assert_eq!(media.target_duration, None);
    assert_eq!(media.playlist_type, None);
    assert_eq!(media.segments[0].program_date_time, None);
}

#[test]
fn a_target_duration_with_a_fraction_is_rounded_up() {
    for (written, read) in [("6.0", 6), ("5.2", 6), ("0.5", 1), ("10", 10)] {
        let media = media(&format!("#EXTM3U\n#EXT-X-TARGETDURATION:{written}\n"));
        assert_eq!(media.target_duration, Some(read), "{written}");
    }
}

#[test]
fn huge_numbers_do_no_harm() {
    let digits = "8".repeat(4_000);
    let text = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:{digits}\n#EXT-X-TARGETDURATION:{digits}.5\n\
         #EXT-X-MEDIA-SEQUENCE:18446744073709551614\n#EXTINF:0.000001,\na.ts\n#EXTINF:1,\nb.ts\n"
    );
    let media = media(&text);
    assert_eq!(media.target_duration, None);
    assert_eq!(media.segments[0].sequence, u64::MAX - 1);
    assert_eq!(media.segments[1].sequence, u64::MAX);
}

#[test]
fn an_i_frames_only_playlist() {
    let text = "#EXTM3U\n#EXT-X-I-FRAMES-ONLY\n#EXTINF:2,\n#EXT-X-BYTERANGE:900@376\nmain.ts\n";
    let media = media(text);
    assert!(media.i_frames_only);
    assert_eq!(ranges(&media), [Some((900, 376))]);
}

#[test]
fn a_media_playlist_is_not_a_master_playlist() {
    let playlist = parse(VOD, &Url::parse(BASE).unwrap()).unwrap();
    assert!(playlist.as_media().is_some());
    assert!(playlist.as_master().is_none());
    assert_eq!(playlist.protection(), Protection::Clear);
}
