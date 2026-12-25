//! Encryption and protection: clear, ordinary AES-128, and DRM.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use allmedia_hls::{
    Aes128, DrmSystem, KeyMethod, Map, MasterPlaylist, MediaPlaylist, Playlist, Protection,
    default_iv, parse,
};
use url::Url;

const BASE: &str = "https://media.test/live/ch1/index.m3u8";

fn playlist(text: &str) -> Playlist {
    parse(text, &Url::parse(BASE).unwrap()).unwrap()
}

fn media(text: &str) -> MediaPlaylist {
    match playlist(text) {
        Playlist::Media(media) => media,
        Playlist::Master(_) => panic!("expected a media playlist"),
    }
}

fn master(text: &str) -> MasterPlaylist {
    match playlist(text) {
        Playlist::Master(master) => master,
        Playlist::Media(_) => panic!("expected a master playlist"),
    }
}

/// A media playlist with one key line in front of two segments.
fn with_key(key_line: &str) -> MediaPlaylist {
    media(&format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:900\n{key_line}\n\
         #EXTINF:4,\na.ts\n#EXTINF:4,\nb.ts\n#EXT-X-ENDLIST\n"
    ))
}

fn drm(system: DrmSystem) -> Protection {
    Protection::Drm(system)
}

fn other(name: &str) -> Protection {
    drm(DrmSystem::Other(name.to_owned()))
}

#[test]
fn no_key_is_clear() {
    let media = media("#EXTM3U\n#EXTINF:4,\na.ts\n");
    assert_eq!(media.protection(), Protection::Clear);
    assert!(!media.protection().is_drm());
    assert_eq!(media.segments[0].protection(), Protection::Clear);
}

#[test]
fn method_none_is_clear() {
    let media = with_key("#EXT-X-KEY:METHOD=NONE");
    assert_eq!(media.protection(), Protection::Clear);
    for segment in &media.segments {
        assert!(segment.keys.is_empty());
        assert_eq!(segment.protection(), Protection::Clear);
        assert_eq!(segment.aes128(), None);
    }
}

#[test]
fn aes_128_is_ordinary_encryption_with_the_key_link_exposed() {
    let media = with_key(r#"#EXT-X-KEY:METHOD=AES-128,URI="keys/k7.bin?exp=99""#);
    assert_eq!(media.protection(), Protection::Aes128);
    assert!(!media.protection().is_drm());

    let segment = &media.segments[0];
    assert_eq!(segment.protection(), Protection::Aes128);
    assert_eq!(segment.keys.len(), 1);
    assert_eq!(segment.keys[0].method, KeyMethod::Aes128);
    assert_eq!(segment.keys[0].key_format, None);
    let aes = segment.aes128().unwrap();
    assert_eq!(
        aes.key_uri.as_str(),
        "https://media.test/live/ch1/keys/k7.bin?exp=99"
    );
}

#[test]
fn without_an_iv_the_sequence_number_is_the_iv_128_bits_big_endian() {
    let media = with_key(r#"#EXT-X-KEY:METHOD=AES-128,URI="k""#);
    assert_eq!(media.segments[0].sequence, 900);
    assert_eq!(
        media.segments[0].keys[0].iv, None,
        "the playlist gives none"
    );
    // 900 = 0x0384
    assert_eq!(
        media.segments[0].aes128().unwrap().iv,
        [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x03, 0x84]
    );
    assert_eq!(
        media.segments[1].aes128().unwrap().iv,
        [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x03, 0x85],
        "each segment has its own"
    );
    assert_eq!(media.segments[1].aes128().unwrap().iv, default_iv(901));
}

#[test]
fn a_large_sequence_number_fills_the_low_eight_bytes() {
    let text = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:72623859790382856\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:4,\na.ts\n";
    // 72623859790382856 = 0x0102030405060708
    assert_eq!(
        media(text).segments[0].aes128().unwrap().iv,
        [0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]
    );
}

#[test]
fn an_iv_in_the_playlist_is_used_for_every_segment_under_the_key() {
    let media =
        with_key(r#"#EXT-X-KEY:METHOD=AES-128,URI="k",IV=0xA0A1A2A3A4A5A6A7A8A9AAABACADAEAF"#);
    let iv = [
        0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae,
        0xaf,
    ];
    assert_eq!(media.segments[0].keys[0].iv, Some(iv));
    assert_eq!(media.segments[0].aes128().unwrap().iv, iv);
    assert_eq!(media.segments[1].aes128().unwrap().iv, iv);
}

#[test]
fn a_key_change_applies_only_from_its_position_on() {
    let text = "#EXTM3U\n\
        #EXT-X-TARGETDURATION:4\n\
        #EXT-X-MEDIA-SEQUENCE:50\n\
        #EXTINF:4,\n\
        clear-50.ts\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"keys/first.bin\",IV=0x00000000000000000000000000000abc\n\
        #EXTINF:4,\n\
        enc-51.ts\n\
        #EXTINF:4,\n\
        enc-52.ts\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.test/second.bin\"\n\
        #EXTINF:4,\n\
        enc-53.ts\n\
        #EXT-X-KEY:METHOD=NONE\n\
        #EXTINF:4,\n\
        clear-54.ts\n\
        #EXT-X-ENDLIST\n";
    let media = media(text);
    assert_eq!(
        media.protection(),
        Protection::Aes128,
        "part of it is encrypted"
    );

    let seen: Vec<Option<(String, [u8; 16])>> = media
        .segments
        .iter()
        .map(|segment| {
            segment
                .aes128()
                .map(|aes| (aes.key_uri.to_string(), aes.iv))
        })
        .collect();
    let mut explicit = [0u8; 16];
    explicit[14] = 0x0a;
    explicit[15] = 0xbc;
    assert_eq!(
        seen,
        [
            None,
            Some((
                "https://media.test/live/ch1/keys/first.bin".to_owned(),
                explicit
            )),
            Some((
                "https://media.test/live/ch1/keys/first.bin".to_owned(),
                explicit
            )),
            // The second key gives no IV: the segment's own number, 53.
            Some(("https://keys.test/second.bin".to_owned(), default_iv(53))),
            None,
        ]
    );

    assert_eq!(media.segments[0].protection(), Protection::Clear);
    assert_eq!(media.segments[2].protection(), Protection::Aes128);
    assert_eq!(media.segments[4].protection(), Protection::Clear);
    assert!(
        Arc::ptr_eq(&media.segments[1].keys[0], &media.segments[2].keys[0]),
        "segments under one key share it"
    );
    assert!(!Arc::ptr_eq(
        &media.segments[2].keys[0],
        &media.segments[3].keys[0]
    ));
}

#[test]
fn sample_aes_and_its_variants_are_drm() {
    for method in ["SAMPLE-AES", "SAMPLE-AES-CTR", "SAMPLE-AES-CENC"] {
        let media = with_key(&format!(
            r#"#EXT-X-KEY:METHOD={method},URI="https://keys.test/k""#
        ));
        assert_eq!(media.protection(), other(method), "{method}");
        assert!(media.protection().is_drm());
        assert_eq!(media.segments[0].protection(), other(method));
        assert_eq!(media.segments[0].aes128(), None, "nothing to decrypt with");
    }
}

#[test]
fn each_drm_key_format_is_reported_with_its_system_named() {
    let cases = [
        (
            r#"#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://vault.test/asset-9",KEYFORMAT="com.apple.streamingkeydelivery",KEYFORMATVERSIONS="1""#,
            DrmSystem::FairPlay,
            "FairPlay",
        ),
        (
            r#"#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://vault.test/asset-9""#,
            DrmSystem::FairPlay,
            "FairPlay",
        ),
        (
            r#"#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI="data:text/plain;base64,AAAAOHBzc2g=",KEYFORMAT="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed",KEYFORMATVERSIONS="1""#,
            DrmSystem::Widevine,
            "Widevine",
        ),
        (
            r#"#EXT-X-KEY:METHOD=SAMPLE-AES,URI="https://licence.test/wv",KEYFORMAT="com.widevine""#,
            DrmSystem::Widevine,
            "Widevine",
        ),
        (
            r#"#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI="data:text/plain;charset=UTF-16;base64,xAEAAAEAAQC6AQ==",KEYFORMAT="com.microsoft.playready",KEYFORMATVERSIONS="1""#,
            DrmSystem::PlayReady,
            "PlayReady",
        ),
        (
            r#"#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI="data:text/plain;base64,AAAA",KEYFORMAT="urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95""#,
            DrmSystem::PlayReady,
            "PlayReady",
        ),
    ];
    for (line, system, name) in cases {
        let media = with_key(line);
        assert_eq!(media.protection(), drm(system.clone()), "{line}");
        assert_eq!(system.to_string(), name);
        for segment in &media.segments {
            assert_eq!(segment.protection(), drm(system.clone()));
            assert_eq!(segment.aes128(), None);
        }
    }
}

#[test]
fn aes_128_under_a_drm_key_format_is_drm_not_ordinary_encryption() {
    let media = with_key(
        r#"#EXT-X-KEY:METHOD=AES-128,URI="https://licence.test/k",KEYFORMAT="com.microsoft.playready""#,
    );
    assert_eq!(media.protection(), drm(DrmSystem::PlayReady));
    assert_eq!(media.segments[0].aes128(), None);
}

#[test]
fn a_key_format_nobody_knows_is_drm_named_by_the_format() {
    let media = with_key(r#"#EXT-X-KEY:METHOD=AES-128,URI="k",KEYFORMAT="com.example.vault""#);
    assert_eq!(media.protection(), other("com.example.vault"));
}

#[test]
fn a_method_nobody_knows_is_drm_named_by_the_method() {
    let media = with_key(r#"#EXT-X-KEY:METHOD=ROT13,URI="k""#);
    assert_eq!(media.protection(), other("ROT13"));
    assert_eq!(
        media.segments[0].keys[0].method,
        KeyMethod::Other("ROT13".to_owned())
    );
}

#[test]
fn keys_for_several_systems_apply_side_by_side() {
    let text = "#EXTM3U\n\
        #EXT-X-TARGETDURATION:4\n\
        #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://vault.test/a\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
        #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n\
        #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,BBBB\",KEYFORMAT=\"com.microsoft.playready\"\n\
        #EXTINF:4,\n\
        a.m4s\n\
        #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://vault.test/b\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
        #EXTINF:4,\n\
        b.m4s\n";
    let media = media(text);
    assert_eq!(
        media.protection(),
        drm(DrmSystem::FairPlay),
        "the first system found is named"
    );

    let systems = |index: usize| -> Vec<Protection> {
        media.segments[index]
            .keys
            .iter()
            .map(|key| key.protection())
            .collect()
    };
    let all = [
        drm(DrmSystem::FairPlay),
        drm(DrmSystem::Widevine),
        drm(DrmSystem::PlayReady),
    ];
    assert_eq!(systems(0), all);
    // The new FairPlay key replaces the old one; the other two stay.
    assert_eq!(
        systems(1),
        [
            drm(DrmSystem::Widevine),
            drm(DrmSystem::PlayReady),
            drm(DrmSystem::FairPlay)
        ]
    );
    let fairplay = |index: usize| {
        let keys = &media.segments[index].keys;
        let key = keys
            .iter()
            .find(|key| key.protection() == drm(DrmSystem::FairPlay))
            .unwrap();
        key.uri.as_ref().unwrap().to_string()
    };
    assert_eq!(fairplay(0), "skd://vault.test/a");
    assert_eq!(fairplay(1), "skd://vault.test/b");
}

#[test]
fn an_ordinary_key_beside_a_drm_key_does_not_make_the_segment_ordinary() {
    let text = "#EXTM3U\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\"\n\
        #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://vault.test/a\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
        #EXTINF:4,\n\
        a.ts\n";
    let media = media(text);
    assert_eq!(media.segments[0].keys.len(), 2);
    assert_eq!(media.segments[0].protection(), drm(DrmSystem::FairPlay));
    assert_eq!(media.segments[0].aes128(), None);
    assert_eq!(media.protection(), drm(DrmSystem::FairPlay));
}

#[test]
fn drm_anywhere_in_the_playlist_marks_the_whole_playlist() {
    let text = "#EXTM3U\n\
        #EXTINF:4,\n\
        clear.ts\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\"\n\
        #EXTINF:4,\n\
        ordinary.ts\n\
        #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://vault.test/a\"\n\
        #EXTINF:4,\n\
        protected.ts\n\
        #EXT-X-KEY:METHOD=NONE\n\
        #EXTINF:4,\n\
        clear-again.ts\n";
    let media = media(text);
    assert_eq!(media.protection(), drm(DrmSystem::FairPlay));
    let each: Vec<Protection> = media
        .segments
        .iter()
        .map(|segment| segment.protection())
        .collect();
    assert_eq!(
        each,
        [
            Protection::Clear,
            Protection::Aes128,
            drm(DrmSystem::FairPlay),
            Protection::Clear
        ]
    );
}

#[test]
fn a_key_no_segment_follows_yet_still_counts() {
    // A live playlist may end on the key of the segments to come.
    let text =
        "#EXTM3U\n#EXTINF:4,\na.ts\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://vault.test/next\"\n";
    let media = media(text);
    assert_eq!(media.segments[0].protection(), Protection::Clear);
    assert_eq!(media.protection(), drm(DrmSystem::FairPlay));
}

#[test]
fn a_master_playlist_without_session_keys_announces_nothing() {
    let master = master("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n");
    assert!(master.session_keys.is_empty());
    assert_eq!(master.protection(), Protection::Clear);
}

#[test]
fn a_session_key_for_ordinary_encryption() {
    let master = master(
        "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"/keys/session.bin\",IV=0x01\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n",
    );
    assert_eq!(master.protection(), Protection::Aes128);
    let key = &master.session_keys[0];
    assert_eq!(
        key.uri.as_ref().unwrap().as_str(),
        "https://media.test/keys/session.bin"
    );
    assert_eq!(key.iv, Some(default_iv(1)));
}

#[test]
fn session_keys_of_each_drm_system_mark_the_master_playlist() {
    let cases = [
        (
            r#"METHOD=SAMPLE-AES,URI="skd://vault.test/s",KEYFORMAT="com.apple.streamingkeydelivery""#,
            DrmSystem::FairPlay,
        ),
        (
            r#"METHOD=SAMPLE-AES-CTR,URI="data:text/plain;base64,AAAA",KEYFORMAT="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed""#,
            DrmSystem::Widevine,
        ),
        (
            r#"METHOD=SAMPLE-AES-CTR,URI="data:text/plain;base64,BBBB",KEYFORMAT="com.microsoft.playready""#,
            DrmSystem::PlayReady,
        ),
        (
            r#"METHOD=SAMPLE-AES,URI="https://keys.test/k""#,
            DrmSystem::Other("SAMPLE-AES".to_owned()),
        ),
    ];
    for (attributes, system) in cases {
        let master = master(&format!(
            "#EXTM3U\n#EXT-X-SESSION-KEY:{attributes}\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n"
        ));
        assert_eq!(master.session_keys.len(), 1);
        assert_eq!(master.protection(), drm(system), "{attributes}");
        assert!(playlist_protection_is_drm(&master));
    }
}

fn playlist_protection_is_drm(master: &MasterPlaylist) -> bool {
    Playlist::Master(master.clone()).protection().is_drm()
}

#[test]
fn drm_among_several_session_keys_wins() {
    let master = master(
        "#EXTM3U\n\
         #EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k.bin\"\n\
         #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",KEYFORMAT=\"com.widevine\"\n\
         #EXT-X-SESSION-KEY:METHOD=NONE\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n",
    );
    assert_eq!(master.session_keys.len(), 2, "METHOD=NONE is no key");
    assert_eq!(master.protection(), drm(DrmSystem::Widevine));
}

#[test]
fn a_session_key_that_cannot_be_read_is_left_out_and_the_rest_is_read() {
    let master = master(
        "#EXTM3U\n\
         #EXT-X-SESSION-KEY:URI=\"no-method.bin\"\n\
         #EXT-X-SESSION-KEY:METHOD=AES-128\n\
         #EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k.bin\",IV=0xNO\n\
         #EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"https://[::1/k.bin\"\n\
         #EXT-X-SESSION-KEY\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n",
    );
    assert!(master.session_keys.is_empty());
    assert_eq!(master.protection(), Protection::Clear);
    assert_eq!(master.variants.len(), 1, "the variant is still there");

    // A key that can be read beside them still counts.
    let master = playlist(
        "#EXTM3U\n\
         #EXT-X-SESSION-KEY:METHOD=AES-128\n\
         #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://vault.test/a\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n",
    );
    let master = master.as_master().unwrap();
    assert_eq!(master.session_keys.len(), 1);
    assert_eq!(master.protection(), drm(DrmSystem::FairPlay));
}

/// The initialization section of the first segment.
fn first_map(media: &MediaPlaylist) -> &Map {
    media.segments[0].map.as_deref().unwrap()
}

const IV_ONE: &str = "IV=0x00000000000000000000000000000001";

#[test]
fn a_map_holds_the_keys_in_force_where_it_stands() {
    // The key stands before the map: it applies to the section too.
    let after_key = media(&format!(
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\",{IV_ONE}\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4,\na.m4s\n"
    ));
    let map = first_map(&after_key);
    assert_eq!(map.keys.len(), 1);
    assert!(
        Arc::ptr_eq(&map.keys[0], &after_key.segments[0].keys[0]),
        "the same key as the segment's, shared"
    );

    // The map stands before the key: the section is not encrypted.
    let before_key = media(&format!(
        "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\",{IV_ONE}\n#EXTINF:4,\na.m4s\n"
    ));
    assert!(first_map(&before_key).keys.is_empty());
    assert_eq!(before_key.segments[0].keys.len(), 1);
}

#[test]
fn a_map_after_an_aes_128_key_is_decrypted_with_that_key_and_its_iv() {
    let media = media(&format!(
        "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"keys/k.bin\",{IV_ONE}\n\
         #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"800@0\"\n#EXTINF:4,\na.m4s\n"
    ));
    let map = first_map(&media);
    assert_eq!(map.protection(), Protection::Aes128);
    let key_uri = Url::parse("https://media.test/live/ch1/keys/k.bin").unwrap();
    assert_eq!(
        map.aes128(),
        Some(Aes128 {
            key_uri: &key_uri,
            iv: default_iv(1), // the written IV, not the sequence number 7
        })
    );
    // The segment under the same key and IV.
    assert_eq!(media.segments[0].aes128(), map.aes128());
}

#[test]
fn a_map_before_the_key_is_clear_while_its_segments_are_encrypted() {
    let media = media(
        "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\"\n#EXTINF:4,\na.m4s\n#EXTINF:4,\nb.m4s\n",
    );
    for segment in &media.segments {
        let map = segment.map.as_deref().unwrap();
        assert_eq!(map.protection(), Protection::Clear);
        assert_eq!(map.aes128(), None);
        assert_eq!(segment.protection(), Protection::Aes128);
        assert!(segment.aes128().is_some());
    }
    assert_eq!(media.protection(), Protection::Aes128);
}

#[test]
fn a_key_change_between_a_map_and_its_segments_leaves_the_map_its_own_key() {
    let media = media(&format!(
        "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:40\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"first.bin\",{IV_ONE}\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"second.bin\"\n\
         #EXTINF:4,\na.m4s\n#EXTINF:4,\nb.m4s\n"
    ));
    let map = first_map(&media).aes128().unwrap();
    assert_eq!(map.key_uri.path(), "/live/ch1/first.bin");
    assert_eq!(map.iv, default_iv(1));

    let segments: Vec<(&str, [u8; 16])> = media
        .segments
        .iter()
        .map(|segment| segment.aes128().unwrap())
        .map(|aes| (aes.key_uri.path(), aes.iv))
        .collect();
    assert_eq!(
        segments,
        [
            ("/live/ch1/second.bin", default_iv(40)),
            ("/live/ch1/second.bin", default_iv(41)),
        ]
    );
    assert!(
        Arc::ptr_eq(
            media.segments[0].map.as_ref().unwrap(),
            media.segments[1].map.as_ref().unwrap()
        ),
        "one map for both segments"
    );
}

#[test]
fn method_none_before_a_map_leaves_it_clear() {
    let media = media(&format!(
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\",{IV_ONE}\n\
         #EXT-X-MAP:URI=\"one.mp4\"\n#EXTINF:4,\na.m4s\n\
         #EXT-X-KEY:METHOD=NONE\n\
         #EXT-X-MAP:URI=\"two.mp4\"\n#EXTINF:4,\nb.m4s\n"
    ));
    let maps: Vec<(&str, Protection)> = media
        .segments
        .iter()
        .map(|segment| segment.map.as_deref().unwrap())
        .map(|map| (map.uri.path(), map.protection()))
        .collect();
    assert_eq!(
        maps,
        [
            ("/live/ch1/one.mp4", Protection::Aes128),
            ("/live/ch1/two.mp4", Protection::Clear),
        ]
    );
    let second = media.segments[1].map.as_deref().unwrap();
    assert!(second.keys.is_empty());
    assert_eq!(second.aes128(), None);
    assert_eq!(media.segments[1].protection(), Protection::Clear);
}

#[test]
fn a_map_under_a_drm_key_is_drm_and_has_nothing_to_decrypt_with() {
    let fairplay = r#"#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://vault.test/a",KEYFORMAT="com.apple.streamingkeydelivery""#;
    let alone = media(&format!(
        "#EXTM3U\n{fairplay}\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4,\na.m4s\n"
    ));
    let map = first_map(&alone);
    assert_eq!(map.protection(), drm(DrmSystem::FairPlay));
    assert_eq!(map.aes128(), None);

    // An ordinary key beside it changes nothing, with or without an IV.
    let both = media(&format!(
        "#EXTM3U\n{fairplay}\n#EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\"\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4,\na.m4s\n"
    ));
    let map = first_map(&both);
    assert_eq!(map.keys.len(), 2);
    assert_eq!(map.protection(), drm(DrmSystem::FairPlay));
    assert_eq!(map.aes128(), None);
}

#[test]
fn what_aes128_hands_out_is_plain_data() {
    let media = with_key(r#"#EXT-X-KEY:METHOD=AES-128,URI="k""#);
    let key_uri = Url::parse("https://media.test/live/ch1/k").unwrap();
    assert_eq!(
        media.segments[0].aes128(),
        Some(Aes128 {
            key_uri: &key_uri,
            iv: default_iv(900)
        })
    );
}

#[test]
fn the_encrypted_playlist_written_for_the_example() {
    let media = media(include_str!("playlists/encrypted.m3u8"));
    assert_eq!(media.protection(), Protection::Aes128);
    assert_eq!(media.media_sequence, 120);
    assert!(media.ended);

    let seen: Vec<(u64, String, [u8; 16])> = media
        .segments
        .iter()
        .map(|segment| {
            let aes = segment.aes128().unwrap();
            (segment.sequence, aes.key_uri.to_string(), aes.iv)
        })
        .collect();
    let written = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let first = "https://media.test/live/ch1/keys/first.bin".to_owned();
    let second = "https://keys.media.test/second.bin?v=2".to_owned();
    assert_eq!(
        seen,
        [
            (120, first.clone(), written),
            (121, first.clone(), written),
            (122, second.clone(), default_iv(122)),
            (123, second, default_iv(123)),
        ]
    );

    let ranges: Vec<Option<(u64, u64)>> = media
        .segments
        .iter()
        .map(|segment| segment.byte_range.map(|range| (range.length, range.offset)))
        .collect();
    assert_eq!(
        ranges,
        [Some((40_000, 812)), Some((38_000, 40_812)), None, None]
    );
    let maps: Vec<&str> = media
        .segments
        .iter()
        .map(|segment| segment.map.as_ref().unwrap().uri.path())
        .collect();
    assert_eq!(
        maps,
        [
            "/live/ch1/packed/all.mp4",
            "/live/ch1/packed/all.mp4",
            "/live/ch1/next/init.mp4",
            "/live/ch1/next/init.mp4"
        ]
    );

    // The first header is encrypted like its segments, the second is clear.
    let packed = media.segments[0].map.as_deref().unwrap();
    assert_eq!(packed.protection(), Protection::Aes128);
    let aes = packed.aes128().unwrap();
    assert_eq!(aes.key_uri.as_str(), first);
    assert_eq!(aes.iv, written);
    let next = media.segments[2].map.as_deref().unwrap();
    assert_eq!(next.protection(), Protection::Clear);
    assert_eq!(next.aes128(), None);
}
