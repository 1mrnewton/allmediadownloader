//! The example playlists of RFC 8216, section 8.
//!
//! Where the document wraps a long tag over several lines for print, the
//! tag is on one line here, as it is in a real playlist.

#![allow(clippy::unwrap_used)]

use allmedia_hls::{
    DrmSystem, MasterPlaylist, MediaPlaylist, MediaType, Playlist, Protection, default_iv, parse,
};
use url::Url;

fn read(text: &str) -> Playlist {
    parse(
        text,
        &Url::parse("http://example.com/main/master.m3u8").unwrap(),
    )
    .unwrap()
}

fn media(text: &str) -> MediaPlaylist {
    match read(text) {
        Playlist::Media(media) => media,
        Playlist::Master(_) => panic!("expected a media playlist"),
    }
}

fn master(text: &str) -> MasterPlaylist {
    match read(text) {
        Playlist::Master(master) => master,
        Playlist::Media(_) => panic!("expected a master playlist"),
    }
}

/// Section 8.1.
#[test]
fn simple_media_playlist() {
    let media = media(
        "#EXTM3U\n\
         #EXT-X-TARGETDURATION:10\n\
         #EXT-X-VERSION:3\n\
         #EXTINF:9.009,\n\
         http://media.example.com/first.ts\n\
         #EXTINF:9.009,\n\
         http://media.example.com/second.ts\n\
         #EXTINF:3.003,\n\
         http://media.example.com/third.ts\n\
         #EXT-X-ENDLIST\n",
    );
    assert_eq!(media.target_duration, Some(10));
    assert_eq!(media.version, Some(3));
    assert_eq!(media.media_sequence, 0);
    assert!(media.ended);
    assert_eq!(media.protection(), Protection::Clear);

    let segments: Vec<(u64, &str, f64)> = media
        .segments
        .iter()
        .map(|segment| (segment.sequence, segment.uri.as_str(), segment.duration))
        .collect();
    assert_eq!(
        segments,
        [
            (0, "http://media.example.com/first.ts", 9.009),
            (1, "http://media.example.com/second.ts", 9.009),
            (2, "http://media.example.com/third.ts", 3.003),
        ]
    );
    assert!((media.total_duration() - 21.021).abs() < 1e-9);
}

/// Section 8.2.
#[test]
fn live_media_playlist_using_https() {
    let media = media(
        "#EXTM3U\n\
         #EXT-X-VERSION:3\n\
         #EXT-X-TARGETDURATION:8\n\
         #EXT-X-MEDIA-SEQUENCE:2680\n\
         \n\
         #EXTINF:7.975,\n\
         https://priv.example.com/fileSequence2680.ts\n\
         #EXTINF:7.941,\n\
         https://priv.example.com/fileSequence2681.ts\n\
         #EXTINF:7.975,\n\
         https://priv.example.com/fileSequence2682.ts\n",
    );
    assert_eq!(media.target_duration, Some(8));
    assert_eq!(media.media_sequence, 2680);
    assert!(media.is_live(), "no EXT-X-ENDLIST");

    let numbers: Vec<u64> = media
        .segments
        .iter()
        .map(|segment| segment.sequence)
        .collect();
    assert_eq!(numbers, [2680, 2681, 2682]);
    assert_eq!(
        media.segments[2].uri.as_str(),
        "https://priv.example.com/fileSequence2682.ts"
    );
    assert_eq!(media.segments[1].duration, 7.941);
}

/// Section 8.3.
#[test]
fn playlist_with_encrypted_media_segments() {
    let media = media(
        "#EXTM3U\n\
         #EXT-X-VERSION:3\n\
         #EXT-X-MEDIA-SEQUENCE:7794\n\
         #EXT-X-TARGETDURATION:15\n\
         \n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"https://priv.example.com/key.php?r=52\"\n\
         \n\
         #EXTINF:2.833,\n\
         http://media.example.com/fileSequence52-A.ts\n\
         #EXTINF:15.0,\n\
         http://media.example.com/fileSequence52-B.ts\n\
         #EXTINF:13.333,\n\
         http://media.example.com/fileSequence52-C.ts\n\
         \n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"https://priv.example.com/key.php?r=53\"\n\
         \n\
         #EXTINF:15.0,\n\
         http://media.example.com/fileSequence53-A.ts\n",
    );
    assert_eq!(media.target_duration, Some(15));
    assert_eq!(media.protection(), Protection::Aes128);
    assert!(media.is_live());

    let keys: Vec<(u64, String, [u8; 16])> = media
        .segments
        .iter()
        .map(|segment| {
            let aes = segment.aes128().unwrap();
            (segment.sequence, aes.key_uri.to_string(), aes.iv)
        })
        .collect();
    let first = "https://priv.example.com/key.php?r=52".to_owned();
    let second = "https://priv.example.com/key.php?r=53".to_owned();
    assert_eq!(
        keys,
        [
            (7794, first.clone(), default_iv(7794)),
            (7795, first.clone(), default_iv(7795)),
            (7796, first, default_iv(7796)),
            (7797, second, default_iv(7797)),
        ]
    );
}

/// Section 8.4.
#[test]
fn master_playlist() {
    let master = master(
        "#EXTM3U\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1280000,AVERAGE-BANDWIDTH=1000000\n\
         http://example.com/low.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2560000,AVERAGE-BANDWIDTH=2000000\n\
         http://example.com/mid.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=7680000,AVERAGE-BANDWIDTH=6000000\n\
         http://example.com/hi.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=65000,CODECS=\"mp4a.40.5\"\n\
         http://example.com/audio-only.m3u8\n",
    );
    let variants: Vec<(Option<u64>, Option<u64>, &str)> = master
        .variants
        .iter()
        .map(|variant| {
            (
                variant.bandwidth,
                variant.average_bandwidth,
                variant.uri.as_str(),
            )
        })
        .collect();
    assert_eq!(
        variants,
        [
            (
                Some(1_280_000),
                Some(1_000_000),
                "http://example.com/low.m3u8"
            ),
            (
                Some(2_560_000),
                Some(2_000_000),
                "http://example.com/mid.m3u8"
            ),
            (
                Some(7_680_000),
                Some(6_000_000),
                "http://example.com/hi.m3u8"
            ),
            (Some(65_000), None, "http://example.com/audio-only.m3u8"),
        ]
    );
    assert_eq!(master.variants[3].codecs, ["mp4a.40.5"]);
    assert!(master.variants[0].codecs.is_empty());
    assert_eq!(master.protection(), Protection::Clear);
}

/// Section 8.5.
#[test]
fn master_playlist_with_i_frames() {
    let master = master(
        "#EXTM3U\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1280000\n\
         low/audio-video.m3u8\n\
         #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=86000,URI=\"low/iframe.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2560000\n\
         mid/audio-video.m3u8\n\
         #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=150000,URI=\"mid/iframe.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=7680000\n\
         hi/audio-video.m3u8\n\
         #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=550000,URI=\"hi/iframe.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=65000,CODECS=\"mp4a.40.5\"\n\
         audio-only.m3u8\n",
    );
    let variants: Vec<(Option<u64>, &str)> = master
        .variants
        .iter()
        .map(|variant| (variant.bandwidth, variant.uri.as_str()))
        .collect();
    assert_eq!(
        variants,
        [
            (
                Some(1_280_000),
                "http://example.com/main/low/audio-video.m3u8"
            ),
            (
                Some(2_560_000),
                "http://example.com/main/mid/audio-video.m3u8"
            ),
            (
                Some(7_680_000),
                "http://example.com/main/hi/audio-video.m3u8"
            ),
            (Some(65_000), "http://example.com/main/audio-only.m3u8"),
        ]
    );
    let iframes: Vec<(Option<u64>, &str)> = master
        .iframe_variants
        .iter()
        .map(|variant| (variant.bandwidth, variant.uri.as_str()))
        .collect();
    assert_eq!(
        iframes,
        [
            (Some(86_000), "http://example.com/main/low/iframe.m3u8"),
            (Some(150_000), "http://example.com/main/mid/iframe.m3u8"),
            (Some(550_000), "http://example.com/main/hi/iframe.m3u8"),
        ]
    );
}

/// Section 8.6.
#[test]
fn master_playlist_with_alternative_audio() {
    let master = master(
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"English\",DEFAULT=YES,AUTOSELECT=YES,LANGUAGE=\"en\",URI=\"main/english-audio.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Deutsch\",DEFAULT=NO,AUTOSELECT=YES,LANGUAGE=\"de\",URI=\"main/german-audio.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Commentary\",DEFAULT=NO,AUTOSELECT=NO,LANGUAGE=\"en\",URI=\"commentary/audio-only.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1280000,CODECS=\"...\",AUDIO=\"aac\"\n\
         low/video-only.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2560000,CODECS=\"...\",AUDIO=\"aac\"\n\
         mid/video-only.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=7680000,CODECS=\"...\",AUDIO=\"aac\"\n\
         hi/video-only.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=65000,CODECS=\"mp4a.40.5\",AUDIO=\"aac\"\n\
         main/english-audio.m3u8\n",
    );
    assert_eq!(master.variants.len(), 4);
    for variant in &master.variants {
        assert_eq!(variant.audio.as_deref(), Some("aac"));
        let audio = master.renditions_for(variant).audio;
        let tracks: Vec<(&str, &str, bool, bool, &str)> = audio
            .iter()
            .map(|track| {
                (
                    track.name.as_deref().unwrap(),
                    track.language.as_deref().unwrap(),
                    track.default,
                    track.autoselect,
                    track.uri.as_ref().unwrap().as_str(),
                )
            })
            .collect();
        assert_eq!(
            tracks,
            [
                (
                    "English",
                    "en",
                    true,
                    true,
                    "http://example.com/main/main/english-audio.m3u8"
                ),
                (
                    "Deutsch",
                    "de",
                    false,
                    true,
                    "http://example.com/main/main/german-audio.m3u8"
                ),
                (
                    "Commentary",
                    "en",
                    false,
                    false,
                    "http://example.com/main/commentary/audio-only.m3u8"
                ),
            ]
        );
    }
    assert_eq!(master.variants[0].codecs, ["..."]);
    assert_eq!(
        master.variants[3].uri.as_str(),
        "http://example.com/main/main/english-audio.m3u8"
    );
}

/// Section 8.7.
#[test]
fn master_playlist_with_alternative_video() {
    let master = master(
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"low\",NAME=\"Main\",DEFAULT=YES,URI=\"low/main/audio-video.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"low\",NAME=\"Centerfield\",DEFAULT=NO,URI=\"low/centerfield/audio-video.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"low\",NAME=\"Dugout\",DEFAULT=NO,URI=\"low/dugout/audio-video.m3u8\"\n\
         \n\
         #EXT-X-STREAM-INF:BANDWIDTH=1280000,CODECS=\"...\",VIDEO=\"low\"\n\
         low/main/audio-video.m3u8\n\
         \n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"mid\",NAME=\"Main\",DEFAULT=YES,URI=\"mid/main/audio-video.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"mid\",NAME=\"Centerfield\",DEFAULT=NO,URI=\"mid/centerfield/audio-video.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"mid\",NAME=\"Dugout\",DEFAULT=NO,URI=\"mid/dugout/audio-video.m3u8\"\n\
         \n\
         #EXT-X-STREAM-INF:BANDWIDTH=2560000,CODECS=\"...\",VIDEO=\"mid\"\n\
         mid/main/audio-video.m3u8\n\
         \n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"hi\",NAME=\"Main\",DEFAULT=YES,URI=\"hi/main/audio-video.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"hi\",NAME=\"Centerfield\",DEFAULT=NO,URI=\"hi/centerfield/audio-video.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"hi\",NAME=\"Dugout\",DEFAULT=NO,URI=\"hi/dugout/audio-video.m3u8\"\n\
         \n\
         #EXT-X-STREAM-INF:BANDWIDTH=7680000,CODECS=\"...\",VIDEO=\"hi\"\n\
         hi/main/audio-video.m3u8\n",
    );
    assert_eq!(master.renditions.len(), 9);
    assert_eq!(master.variants.len(), 3);

    for (variant, group) in master.variants.iter().zip(["low", "mid", "hi"]) {
        assert_eq!(variant.video.as_deref(), Some(group));
        let joined = master.renditions_for(variant);
        assert!(joined.audio.is_empty());
        let angles: Vec<(&str, bool, String)> = joined
            .video
            .iter()
            .map(|angle| {
                assert_eq!(angle.kind, MediaType::Video);
                (
                    angle.name.as_deref().unwrap(),
                    angle.default,
                    angle.uri.as_ref().unwrap().to_string(),
                )
            })
            .collect();
        let link =
            |angle: &str| format!("http://example.com/main/{group}/{angle}/audio-video.m3u8");
        assert_eq!(
            angles,
            [
                ("Main", true, link("main")),
                ("Centerfield", false, link("centerfield")),
                ("Dugout", false, link("dugout")),
            ]
        );
        // The variant's own link is its default angle.
        assert_eq!(variant.uri.as_str(), link("main"));
    }
}

/// Not in the document: a playlist shaped like the one of section 8.3, under
/// a DRM key instead of an openly served one, for contrast.
#[test]
fn the_same_playlist_under_a_drm_key_is_not_ordinary_encryption() {
    let media = media(
        "#EXTM3U\n\
         #EXT-X-VERSION:5\n\
         #EXT-X-TARGETDURATION:15\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://priv.example.com/key52\",KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n\
         #EXTINF:15.0,\n\
         http://media.example.com/fileSequence52-A.ts\n",
    );
    assert_eq!(media.protection(), Protection::Drm(DrmSystem::FairPlay));
    assert_eq!(media.segments[0].aes128(), None);
}
