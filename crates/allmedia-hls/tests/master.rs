//! Master playlists: variants, renditions and the join between them.

#![allow(clippy::unwrap_used)]

use allmedia_hls::{
    HlsError, MasterPlaylist, MediaType, Playlist, Protection, Rendition, Resolution, parse,
};
use url::Url;

const MASTER: &str = include_str!("playlists/master.m3u8");
const BASE: &str = "https://media.test/vod/show-42/master.m3u8?session=xyz";

fn master_at(text: &str, base: &str) -> MasterPlaylist {
    match parse(text, &Url::parse(base).unwrap()) {
        Ok(Playlist::Master(master)) => master,
        other => panic!("expected a master playlist, got {other:?}"),
    }
}

fn master(text: &str) -> MasterPlaylist {
    master_at(text, BASE)
}

fn names<'a>(renditions: &[&'a Rendition]) -> Vec<&'a str> {
    renditions
        .iter()
        .map(|rendition| rendition.name.as_deref().unwrap_or(""))
        .collect()
}

#[test]
fn the_playlist_level_tags() {
    let master = master(MASTER);
    assert_eq!(master.version, Some(6));
    assert!(master.independent_segments);
    assert_eq!(master.variants.len(), 4);
    assert_eq!(master.iframe_variants.len(), 1);
    assert_eq!(master.renditions.len(), 6);
    assert!(master.session_keys.is_empty());
    assert_eq!(master.protection(), Protection::Clear);
}

#[test]
fn each_variant_has_its_bandwidth_resolution_frame_rate_codecs_and_link() {
    let master = master(MASTER);

    let low = &master.variants[0];
    assert_eq!(low.bandwidth, Some(900_000));
    assert_eq!(low.average_bandwidth, Some(750_000));
    assert_eq!(
        low.resolution,
        Some(Resolution {
            width: 640,
            height: 360
        })
    );
    assert_eq!(low.frame_rate, Some(25.0));
    assert_eq!(low.codecs, ["avc1.4d401e", "mp4a.40.2"]);
    assert_eq!(
        low.uri.as_str(),
        "https://media.test/vod/show-42/video/360p/index.m3u8"
    );

    let mid = &master.variants[1];
    assert_eq!(mid.bandwidth, Some(2_800_000));
    assert_eq!(mid.average_bandwidth, Some(2_400_000));
    assert_eq!(
        mid.resolution,
        Some(Resolution {
            width: 1280,
            height: 720
        })
    );
    assert_eq!(mid.frame_rate, Some(50.0));
    assert_eq!(mid.codecs, ["avc1.64001f", "mp4a.40.2"]);
    assert_eq!(
        mid.uri.as_str(),
        "https://media.test/vod/show-42/video/720p/index.m3u8?token=abc&exp=1"
    );

    let high = &master.variants[2];
    assert_eq!(high.bandwidth, Some(6_500_000));
    assert_eq!(high.average_bandwidth, None);
    assert_eq!(
        high.resolution,
        Some(Resolution {
            width: 1920,
            height: 1080
        })
    );
    assert_eq!(high.frame_rate, Some(59.94));
    assert_eq!(
        high.codecs,
        ["hvc1.2.4.L123.B0", "ec-3"],
        "spaces after the comma are dropped"
    );
    assert_eq!(
        high.uri.as_str(),
        "https://cdn-b.media.test/show-42/1080p/index.m3u8"
    );

    let audio_only = &master.variants[3];
    assert_eq!(audio_only.bandwidth, Some(130_000));
    assert_eq!(audio_only.resolution, None);
    assert_eq!(audio_only.frame_rate, None);
    assert_eq!(audio_only.codecs, ["mp4a.40.2"]);
    assert_eq!(
        audio_only.uri.as_str(),
        "https://media.test/vod/show-42/audio/en/stereo.m3u8"
    );
}

#[test]
fn a_variant_names_its_groups() {
    let master = master(MASTER);
    let low = &master.variants[0];
    assert_eq!(low.audio.as_deref(), Some("stereo"));
    assert_eq!(low.video, None);
    assert_eq!(low.subtitles.as_deref(), Some("subs"));
    assert_eq!(low.closed_captions.as_deref(), Some("cc"));

    assert_eq!(
        master.variants[1].closed_captions, None,
        "CLOSED-CAPTIONS=NONE"
    );
    assert_eq!(master.variants[2].audio.as_deref(), Some("surround"));
    assert_eq!(master.variants[3].subtitles, None);
}

#[test]
fn a_variant_is_joined_with_the_audio_renditions_of_its_group() {
    let master = master(MASTER);

    let stereo = master.renditions_for(&master.variants[0]).audio;
    assert_eq!(names(&stereo), ["English", "Twi"]);
    assert_eq!(stereo[0].language.as_deref(), Some("en"));
    assert!(stereo[0].default);
    assert!(stereo[0].autoselect);
    assert_eq!(stereo[0].channels.as_deref(), Some("2"));
    assert_eq!(stereo[0].channel_count(), Some(2));
    assert_eq!(
        stereo[0].uri.as_ref().map(Url::as_str),
        Some("https://media.test/vod/show-42/audio/en/stereo.m3u8")
    );
    assert_eq!(stereo[1].language.as_deref(), Some("tw"));
    assert!(!stereo[1].default);
    assert!(stereo[1].autoselect);
    assert_eq!(
        stereo[1].uri.as_ref().map(Url::as_str),
        Some("https://media.test/vod/show-42/audio/tw/stereo.m3u8")
    );

    let surround = master.renditions_for(&master.variants[2]).audio;
    assert_eq!(
        names(&surround),
        ["English, 5.1 surround"],
        "the comma is part of the name"
    );
    assert_eq!(surround[0].language.as_deref(), Some("en"));
    assert!(surround[0].default);
    assert_eq!(surround[0].channel_count(), Some(6));

    // The same group again for the other variants that name it.
    assert_eq!(
        names(&master.renditions_for(&master.variants[1]).audio),
        ["English", "Twi"]
    );
    assert_eq!(
        names(&master.renditions_for(&master.variants[3]).audio),
        ["English", "Twi"]
    );
}

#[test]
fn subtitles_and_captions_are_joined_too() {
    let master = master(MASTER);
    let joined = master.renditions_for(&master.variants[0]);

    assert_eq!(names(&joined.subtitles), ["English", "Français (forcé)"]);
    assert!(!joined.subtitles[0].forced);
    assert!(joined.subtitles[1].forced);
    assert_eq!(joined.subtitles[1].language.as_deref(), Some("fr"));
    assert_eq!(
        joined.subtitles[1].uri.as_ref().map(Url::as_str),
        Some("https://media.test/vod/show-42/subs/fr-forced.m3u8")
    );

    assert_eq!(names(&joined.closed_captions), ["English captions"]);
    assert_eq!(joined.closed_captions[0].kind, MediaType::ClosedCaptions);
    assert_eq!(
        joined.closed_captions[0].instream_id.as_deref(),
        Some("CC1")
    );
    assert_eq!(
        joined.closed_captions[0].uri, None,
        "captions travel inside the video"
    );

    assert!(joined.video.is_empty());
    let audio_only = master.renditions_for(&master.variants[3]);
    assert!(audio_only.subtitles.is_empty());
    assert!(audio_only.closed_captions.is_empty());
}

#[test]
fn a_group_is_found_by_kind_and_name() {
    let master = master(MASTER);
    assert_eq!(master.group(&MediaType::Audio, "stereo").count(), 2);
    assert_eq!(master.group(&MediaType::Audio, "surround").count(), 1);
    assert_eq!(master.group(&MediaType::Subtitles, "subs").count(), 2);
    assert_eq!(
        master.group(&MediaType::Subtitles, "stereo").count(),
        0,
        "the kind must fit"
    );
    assert_eq!(master.group(&MediaType::Audio, "nothing").count(), 0);
}

#[test]
fn a_group_that_does_not_exist_joins_to_nothing() {
    let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"gone\"\nv.m3u8\n";
    let master = master(text);
    assert_eq!(master.variants[0].audio.as_deref(), Some("gone"));
    assert!(master.renditions_for(&master.variants[0]).audio.is_empty());
}

#[test]
fn i_frame_variants_are_kept_apart() {
    let master = master(MASTER);
    assert!(
        master
            .variants
            .iter()
            .all(|variant| !variant.uri.path().contains("iframes"))
    );

    let iframes = &master.iframe_variants[0];
    assert_eq!(
        iframes.uri.as_str(),
        "https://media.test/vod/show-42/video/720p/iframes.m3u8"
    );
    assert_eq!(iframes.bandwidth, Some(120_000));
    assert_eq!(iframes.average_bandwidth, Some(90_000));
    assert_eq!(
        iframes.resolution,
        Some(Resolution {
            width: 1280,
            height: 720
        })
    );
    assert_eq!(iframes.codecs, ["avc1.64001f"]);
    assert_eq!(iframes.video, None);
}

#[test]
fn an_i_frame_variant_without_a_usable_link_is_left_out_and_the_rest_is_read() {
    let text = "#EXTM3U\n\
        #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=86000\n\
        #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=86000,URI=\"\"\n\
        #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=86000,URI=\"https://[::1/iframes.m3u8\"\n\
        #EXT-X-I-FRAME-STREAM-INF\n\
        #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=90000,URI=\"v/360-iframes.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=800000\n\
        v/360.m3u8\n";
    let master = master(text);
    assert_eq!(master.iframe_variants.len(), 1);
    assert_eq!(master.iframe_variants[0].bandwidth, Some(90_000));
    assert_eq!(master.variants.len(), 1, "the variant is still there");
}

#[test]
fn links_resolve_against_the_playlists_own_url() {
    let text = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=1\n\
        low.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2\n\
        ./sub/dir/mid.m3u8?quality=2&sig=a%2Fb\n\
        #EXT-X-STREAM-INF:BANDWIDTH=3\n\
        ../other/high.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=4\n\
        /root/top.m3u8?x=1\n\
        #EXT-X-STREAM-INF:BANDWIDTH=5\n\
        //cdn.test/edge.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=6\n\
        http://plain.test:8080/a/b.m3u8?k=v#frag\n\
        #EXT-X-STREAM-INF:BANDWIDTH=7\n\
        ?only=query\n";
    let master = master_at(text, "https://media.test/vod/show/master.m3u8?session=xyz");
    let links: Vec<&str> = master
        .variants
        .iter()
        .map(|variant| variant.uri.as_str())
        .collect();
    assert_eq!(
        links,
        [
            "https://media.test/vod/show/low.m3u8",
            "https://media.test/vod/show/sub/dir/mid.m3u8?quality=2&sig=a%2Fb",
            "https://media.test/vod/other/high.m3u8",
            "https://media.test/root/top.m3u8?x=1",
            "https://cdn.test/edge.m3u8",
            "http://plain.test:8080/a/b.m3u8?k=v#frag",
            "https://media.test/vod/show/master.m3u8?only=query",
        ]
    );
}

#[test]
fn the_base_urls_own_query_is_not_carried_to_relative_links() {
    let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv/index.m3u8\n";
    let master = master_at(text, "https://media.test/a/b/master.m3u8?token=secret#top");
    assert_eq!(
        master.variants[0].uri.as_str(),
        "https://media.test/a/b/v/index.m3u8"
    );
}

#[test]
fn crlf_a_byte_order_mark_and_stray_spaces_change_nothing() {
    let plain = master(MASTER);
    let crlf = MASTER.replace('\n', "\r\n");
    assert_eq!(master(&crlf), plain);
    assert_eq!(master(&format!("\u{feff}{crlf}")), plain);
    let padded: String = MASTER
        .lines()
        .map(|line| format!("  {line} \t\n"))
        .collect();
    assert_eq!(master(&padded), plain);
}

#[test]
fn blank_lines_and_comments_may_stand_between_a_variant_and_its_link() {
    let text =
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=5\n\n# the link follows\n#EXT-X-UNKNOWN\nv.m3u8\n";
    let master = master(text);
    assert_eq!(master.variants.len(), 1);
    assert_eq!(master.variants[0].bandwidth, Some(5));
}

#[test]
fn descriptive_values_that_cannot_be_read_are_left_out() {
    let text = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=fast,AVERAGE-BANDWIDTH=-5,RESOLUTION=wide,FRAME-RATE=0,CODECS=avc1.4d401e\n\
        a.m3u8\n\
        #EXT-X-STREAM-INF:PROGRAM-ID=1\n\
        b.m3u8\n\
        #EXT-X-STREAM-INF\n\
        c.m3u8\n";
    let master = master(text);
    assert_eq!(master.variants.len(), 3);
    let first = &master.variants[0];
    assert_eq!(first.bandwidth, None);
    assert_eq!(first.average_bandwidth, None);
    assert_eq!(first.resolution, None);
    assert_eq!(first.frame_rate, None);
    assert_eq!(
        first.codecs,
        ["avc1.4d401e"],
        "codecs without quotes are still read"
    );
    assert_eq!(master.variants[1].bandwidth, None);
    assert_eq!(
        master.variants[2].uri.as_str(),
        "https://media.test/vod/show-42/c.m3u8"
    );
}

#[test]
fn huge_numbers_read_as_absent() {
    let digits = "7".repeat(5_000);
    let text = format!(
        "#EXTM3U\n#EXT-X-VERSION:{digits}\n\
         #EXT-X-STREAM-INF:BANDWIDTH={digits},RESOLUTION={digits}x{digits},FRAME-RATE={digits}\nv.m3u8\n"
    );
    let master = master(&text);
    assert_eq!(master.version, None);
    assert_eq!(master.variants[0].bandwidth, None);
    assert_eq!(master.variants[0].resolution, None);
    assert_eq!(master.variants[0].frame_rate, None);
}

#[test]
fn a_rendition_without_its_type_or_group_is_left_out_and_the_rest_is_read() {
    let text = "#EXTM3U\n\
        #EXT-X-MEDIA:GROUP-ID=\"aac\",NAME=\"No type\",URI=\"a/none.m3u8\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,NAME=\"No group\",URI=\"a/lost.m3u8\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"\",NAME=\"Empty group\"\n\
        #EXT-X-MEDIA:TYPE=,GROUP-ID=\"aac\",NAME=\"Empty type\"\n\
        #EXT-X-MEDIA\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"English\",LANGUAGE=\"en\",URI=\"a/en.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=800000,AUDIO=\"aac\"\n\
        v/360.m3u8\n";
    let master = master(text);
    assert_eq!(master.renditions.len(), 1);
    assert_eq!(master.variants.len(), 1, "the variant is still there");
    let joined = master.renditions_for(&master.variants[0]);
    assert_eq!(names(&joined.audio), ["English"]);
}

#[test]
fn renditions_of_kinds_not_known_yet_are_kept() {
    let text = "#EXTM3U\n#EXT-X-MEDIA:TYPE=HAPTICS,GROUP-ID=\"h\",NAME=\"Rumble\"\n";
    let master = master(text);
    assert_eq!(
        master.renditions[0].kind,
        MediaType::Other("HAPTICS".to_owned())
    );
    assert_eq!(master.renditions[0].name.as_deref(), Some("Rumble"));
    assert!(!master.renditions[0].default);
}

#[test]
fn channels_with_extra_parts_still_count() {
    let text = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Atmos\",CHANNELS=\"16/JOC\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Odd\",CHANNELS=\"many\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\"\n";
    let master = master(text);
    assert_eq!(master.renditions[0].channel_count(), Some(16));
    assert_eq!(master.renditions[1].channel_count(), None);
    assert_eq!(master.renditions[2].channel_count(), None);
    assert_eq!(master.renditions[2].name, None);
}

#[test]
fn a_master_playlist_is_not_a_media_playlist() {
    let playlist = parse(MASTER, &Url::parse(BASE).unwrap()).unwrap();
    assert!(playlist.as_master().is_some());
    assert!(playlist.as_media().is_none());
    assert_eq!(playlist.protection(), Protection::Clear);
    assert_ne!(parse("", &Url::parse(BASE).unwrap()), Ok(playlist));
    assert_eq!(
        parse("", &Url::parse(BASE).unwrap()),
        Err(HlsError::MissingHeader)
    );
}
