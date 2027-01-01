//! Stream manifests as lists of formats: the pure functions, and `read` and
//! the generic extractor against a local server.

use std::collections::HashSet;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Extractor, Generic, Selection, Selector, Url,
    manifest::{MAX_FORMATS, NO_SOUND, dash_formats, hls_formats, read},
    types::{Format, FormatKind, MediaInfo, PlaylistEntry, Protocol},
    util::is_noted,
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, PageServer, serve_pages_logged};

const HLS: &str = "application/vnd.apple.mpegurl";
const DASH: &str = "application/dash+xml";

const WIDEVINE: &str =
    r#"<ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>"#;
const FAIRPLAY: &str = r#"METHOD=SAMPLE-AES,URI="skd://keys.test/1",KEYFORMAT="com.apple.streamingkeydelivery",KEYFORMATVERSIONS="1""#;

/// Four qualities, two languages, subtitles and key frames. Every link ends
/// in `signature`.
fn master(signature: &str) -> String {
    r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="English",LANGUAGE="en",DEFAULT=YES,AUTOSELECT=YES,URI="audio/en.m3u8?SIG"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="Twi (Asante)",LANGUAGE="tw",AUTOSELECT=YES,URI="audio/tw.m3u8?SIG"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="English",LANGUAGE="en",URI="subs/en.m3u8?SIG"
#EXT-X-STREAM-INF:BANDWIDTH=900000,AVERAGE-BANDWIDTH=750000,RESOLUTION=640x360,FRAME-RATE=25.000,CODECS="avc1.4d401e,mp4a.40.2",AUDIO="aac",SUBTITLES="subs"
360/index.m3u8?SIG
#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720,FRAME-RATE=50.000,CODECS="avc1.64001f,mp4a.40.2",AUDIO="aac",SUBTITLES="subs"
720/index.m3u8?SIG
#EXT-X-STREAM-INF:BANDWIDTH=6500000,RESOLUTION=1920x1080,FRAME-RATE=59.940,CODECS="hvc1.2.4.L123.B0,mp4a.40.2",AUDIO="aac",SUBTITLES="subs"
/other/1080/index.m3u8?SIG
#EXT-X-STREAM-INF:BANDWIDTH=6500000,RESOLUTION=1080x1920,CODECS="avc1.640028,mp4a.40.2",AUDIO="aac"
https://cdn-b.test/portrait/index.m3u8?SIG
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=120000,RESOLUTION=1280x720,CODECS="avc1.64001f",URI="720/iframes.m3u8?SIG"
"#
    .replace("SIG", signature)
}

fn quality(tags: &str) -> String {
    format!("#EXTM3U\n#EXT-X-TARGETDURATION:6\n{tags}#EXTINF:6,\na.ts\n#EXTINF:4.5,\nb.ts\n")
}

fn representation(id: &str, attributes: &str) -> String {
    format!("<Representation id=\"{id}\" {attributes}><BaseURL>f</BaseURL></Representation>")
}

fn set(mime: &str, inside: &str) -> String {
    format!("<AdaptationSet mimeType=\"{mime}\">{inside}</AdaptationSet>")
}

fn mpd(periods: &[String]) -> String {
    let periods: String = periods
        .iter()
        .map(|inside| format!("<Period duration=\"PT10S\">{inside}</Period>"))
        .collect();
    format!("<?xml version=\"1.0\"?><MPD type=\"static\">{periods}</MPD>")
}

/// Three pictures, two sounds, each with a signed link.
fn five(signature: &str) -> String {
    let one = |id: &str, link: &str, attributes: &str| {
        format!(
            "<Representation id=\"{id}\" {attributes}>\
             <BaseURL>{link}?{signature}</BaseURL></Representation>"
        )
    };
    let video = [
        one("v/360", "a", r#"bandwidth="800000" width="640" height="360" codecs="avc1.4d401e""#),
        one("v/720", "b", r#"bandwidth="2500000" width="1280" height="720" codecs="avc1.64001f" frameRate="30000/1001""#),
        one("v 720", "c", r#"bandwidth="2000000" width="1280" height="720" codecs="hvc1.1.6.L93""#),
    ]
    .concat();
    let sound = format!(
        r#"<AdaptationSet mimeType="audio/mp4" lang="en"><Label>English</Label>{}</AdaptationSet>
           <AdaptationSet mimeType="audio/webm" lang="tw">
           <Role schemeIdUri="urn:mpeg:dash:role:2011" value="dub"/>{}</AdaptationSet>"#,
        one("a1", "d", r#"bandwidth="128000" codecs="mp4a.40.2""#),
        one("a2", "e", r#"bandwidth="96000" codecs="opus""#),
    );
    let text = set("text/vtt", &one("t", "f", ""));
    mpd(&[set("video/mp4", &video) + &sound + &text])
}

fn hls(text: &str) -> Vec<Format> {
    let base = Url::parse("https://cdn.test/show/master.m3u8").expect("url");
    let playlist = allmedia_hls::parse(text, &base).expect("playlist");
    hls_formats(playlist.as_master().expect("master"))
}

fn dash(text: &str) -> Vec<Format> {
    let link = Url::parse("https://cdn.test/show/manifest.mpd?t=1").expect("url");
    dash_formats(&allmedia_dash::parse(text, &link).expect("manifest"), &link)
}

fn ids(formats: &[Format]) -> Vec<&str> {
    formats.iter().map(|f| f.id.as_str()).collect()
}

fn by_id<'a>(formats: &'a [Format], id: &str) -> &'a Format {
    let found = formats.iter().find(|f| f.id == id);
    found.unwrap_or_else(|| panic!("no {id} in {:?}", ids(formats)))
}

fn cx() -> ExtractCx {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    ExtractCx::new(Net::new(&config).expect("net"))
}

fn url(server: &PageServer, path: &str) -> Url {
    Url::parse(&format!("{}{path}", server.base)).expect("url")
}

fn paths(server: &PageServer) -> Vec<String> {
    let log = server.request_log.lock().expect("log");
    log.iter().map(|r| r.path.clone()).collect()
}

async fn page(server: &PageServer) -> Result<MediaInfo, ExtractError> {
    match Generic.extract(&cx(), &url(server, "/watch")).await? {
        Extraction::Media(info) => Ok(*info),
        other => panic!("expected media, got {other:?}"),
    }
}

#[test]
fn an_hls_master_with_separate_sound() {
    let formats = hls(&master("s=1"));
    assert_eq!(
        ids(&formats),
        [
            "hls-360p-750",
            "hls-720p-2800",
            "hls-1080p-6500-2",
            "hls-1080p-6500",
            "hls-audio-tw",
            "hls-audio-en",
        ]
    );
    for (id, size, fps, codec, link) in [
        (
            "hls-360p-750",
            (640, 360),
            Some(25.0),
            "avc1.4d401e",
            "https://cdn.test/show/360/index.m3u8?s=1",
        ),
        (
            "hls-720p-2800",
            (1280, 720),
            Some(50.0),
            "avc1.64001f",
            "https://cdn.test/show/720/index.m3u8?s=1",
        ),
        (
            "hls-1080p-6500",
            (1920, 1080),
            Some(59.94),
            "hvc1.2.4.L123.B0",
            "https://cdn.test/other/1080/index.m3u8?s=1",
        ),
        (
            "hls-1080p-6500-2",
            (1080, 1920),
            None,
            "avc1.640028",
            "https://cdn-b.test/portrait/index.m3u8?s=1",
        ),
    ] {
        let f = by_id(&formats, id);
        assert_eq!((f.kind, f.protocol), (FormatKind::VideoOnly, Protocol::Hls));
        assert_eq!((f.width, f.height), (Some(size.0), Some(size.1)), "{id}");
        assert_eq!(f.fps, fps, "{id}");
        assert_eq!(f.vcodec.as_deref(), Some(codec));
        assert_eq!((&f.acodec, &f.track, f.filesize), (&None, &None, None));
        assert_eq!((f.url.as_str(), f.ext.as_str()), (link, "mp4"));
    }
    for (id, name, language) in [
        ("hls-audio-en", "English", "en"),
        ("hls-audio-tw", "Twi (Asante)", "tw"),
    ] {
        let f = by_id(&formats, id);
        assert_eq!((f.kind, f.protocol), (FormatKind::AudioOnly, Protocol::Hls));
        assert_eq!(f.note.as_deref(), Some(name));
        assert_eq!(f.language.as_deref(), Some(language));
        assert_eq!(f.acodec.as_deref(), Some("mp4a.40.2"));
        assert_eq!((&f.vcodec, &f.track), (&None, &None));
        let link = format!("https://cdn.test/show/audio/{language}.m3u8?s=1");
        assert_eq!((f.url.as_str(), f.ext.as_str()), (link.as_str(), "m4a"));
    }

    // The selector works on them like on anything else.
    let pick = |selector: &str| match Selector::parse(selector)
        .expect("ok")
        .select(&formats, None)
    {
        Some(Selection::Merge { video, audio }) => (video.id.as_str(), audio.id.as_str()),
        other => panic!("{other:?}"),
    };
    assert_eq!(pick("bv*[res<=720]+ba"), ("hls-720p-2800", "hls-audio-en"));
    assert_eq!(
        pick("bv[width>=1920]+ba[language=tw]"),
        ("hls-1080p-6500", "hls-audio-tw")
    );
}

#[test]
fn a_dash_manifest_with_video_and_sound() {
    let formats = dash(&five("s=1"));
    assert_eq!(
        ids(&formats),
        [
            "dash-v-360",
            "dash-v-720-2",
            "dash-v-720",
            "dash-a2",
            "dash-a1"
        ]
    );
    let tracks: HashSet<_> = formats.iter().map(|f| f.track.as_deref()).collect();
    let want = ["v/360", "v/720", "v 720", "a1", "a2"].map(Some);
    assert_eq!(tracks, HashSet::from(want));
    for f in &formats {
        assert_eq!(f.protocol, Protocol::Dash);
        assert_eq!(f.url.as_str(), "https://cdn.test/show/manifest.mpd?t=1");
        assert_eq!(f.filesize, None);
    }

    let video = by_id(&formats, "dash-v-720");
    assert_eq!(video.kind, FormatKind::VideoOnly);
    assert_eq!((video.width, video.height), (Some(1280), Some(720)));
    assert_eq!((video.fps, video.tbr_kbps), (Some(29.97003), Some(2500)));
    assert_eq!(video.vcodec.as_deref(), Some("avc1.64001f"));
    assert_eq!(video.ext, "mp4");

    let sound = by_id(&formats, "dash-a1");
    assert_eq!(
        (sound.kind, sound.ext.as_str()),
        (FormatKind::AudioOnly, "m4a")
    );
    assert_eq!(sound.acodec.as_deref(), Some("mp4a.40.2"));
    assert_eq!(sound.language.as_deref(), Some("en"));
    assert_eq!(sound.note.as_deref(), Some("English"));
    let dub = by_id(&formats, "dash-a2");
    assert_eq!(
        (dub.ext.as_str(), dub.note.as_deref()),
        ("webm", Some("dub"))
    );
}

/// The id, the bitrate, the codec and the note of each sound track.
type Sound<'a> = (&'a str, Option<u32>, &'a str, &'a str);

fn sounds(formats: &[Format]) -> Vec<Sound<'_>> {
    let sounds = formats.iter().filter(|f| f.kind == FormatKind::AudioOnly);
    sounds
        .map(|f| {
            let codec = f.acodec.as_deref().unwrap_or_default();
            let note = f.note.as_deref().unwrap_or_default();
            (f.id.as_str(), f.tbr_kbps, codec, note)
        })
        .collect()
}

/// How real sites list the sound tracks of a video, one group for each. The
/// names alone do not tell one from another.
#[test]
fn sound_tracks_with_one_name() {
    let video = |kbps: u32, codec: &str, group: &str| {
        format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={kbps}000,RESOLUTION=640x360,\
             CODECS=\"avc1.4d401e,{codec}\",AUDIO=\"{group}\"\nv{kbps}.m3u8\n"
        )
    };

    // The number in the path is the bitrate, in bit/s.
    let mut text = "#EXTM3U\n".to_owned();
    for (kbps, rate) in [(300, 32), (900, 64), (2500, 128)] {
        text += &format!(
            "#EXT-X-MEDIA:NAME=\"Audio\",TYPE=AUDIO,GROUP-ID=\"audio-{rate}000\",\
             AUTOSELECT=YES,URI=\"/pu/pl/mp4a/{rate}000/token.m3u8\"\n"
        );
        text += &video(kbps, "mp4a.40.2", &format!("audio-{rate}000"));
    }
    assert_eq!(
        sounds(&hls(&text)),
        [
            ("hls-audio-audio", Some(32), "mp4a.40.2", "Audio"),
            ("hls-audio-audio-2", Some(64), "mp4a.40.2", "Audio"),
            ("hls-audio-audio-3", Some(128), "mp4a.40.2", "Audio"),
        ]
    );

    // Two generations of one packager, which write kbit/s in the file's name.
    let text = "#EXTM3U\n\
        #EXT-X-MEDIA:URI=\"HLS_AUDIO_160_K_v4.m3u8\",TYPE=AUDIO,GROUP-ID=\"audio-0\",\
        NAME=\"Default\",DEFAULT=YES,AUTOSELECT=YES\n\
        #EXT-X-MEDIA:URI=\"HLS_AUDIO_64_K_v4.m3u8\",TYPE=AUDIO,GROUP-ID=\"audio-1\",\
        NAME=\"Default\",DEFAULT=YES,AUTOSELECT=YES\n"
        .to_owned()
        + &video(900, "mp4a.40.2", "audio-0")
        + &video(300, "mp4a.40.5", "audio-1");
    assert_eq!(
        sounds(&hls(&text)),
        [
            ("hls-audio-default-2", Some(64), "mp4a.40.5", "Default"),
            ("hls-audio-default", Some(160), "mp4a.40.2", "Default"),
        ]
    );
    let text = text.replace("_K_v4", "").replace("160", "128");
    let rates: Vec<_> = sounds(&hls(&text)).iter().map(|s| s.1).collect();
    assert_eq!(rates, [Some(64), Some(128)]);

    // Channels are stated, and the codecs by the videos. No bitrate is.
    let mut text = "#EXTM3U\n".to_owned();
    for (group, channels, codec) in [("a1", 2, "mp4a.40.2"), ("a2", 6, "ac-3"), ("a3", 6, "ec-3")] {
        text += &format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"{group}\",NAME=\"English\",\
             LANGUAGE=\"en-US\",AUTOSELECT=YES,DEFAULT=YES,CHANNELS=\"{channels}\",\
             URI=\"{group}/prog_index.m3u8\"\n"
        );
        text += &video(2500, codec, group);
    }
    assert_eq!(
        sounds(&hls(&text)),
        [
            ("hls-audio-en-us-3", None, "ec-3", "English, 5.1, E-AC-3"),
            ("hls-audio-en-us-2", None, "ac-3", "English, 5.1, AC-3"),
            ("hls-audio-en-us", None, "mp4a.40.2", "English, stereo"),
        ]
    );

    // Nothing is stated at all: what is left is the id of the group.
    let text = text
        .replace("ac-3", "mp4a.40.2")
        .replace("ec-3", "mp4a.40.2");
    let text = text
        .replace(",CHANNELS=\"2\"", "")
        .replace(",CHANNELS=\"6\"", "");
    let formats = hls(&text);
    let notes: Vec<_> = sounds(&formats).iter().map(|s| s.3).collect();
    assert_eq!(notes, ["English, a3", "English, a2", "English, a1"]);
}

/// Only the worse of two tracks says how good it is. The selector must not
/// take it for that.
#[test]
fn a_track_that_states_its_bitrate_is_no_better_for_it() {
    let master = |lo: [&str; 3], hi: [&str; 3]| {
        let track = |[group, name, link]: [&str; 3]| {
            format!(
                "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"{group}\",LANGUAGE=\"en\",{name},\
                 AUTOSELECT=YES,URI=\"{link}\"\n"
            )
        };
        let video = |height: u32, kbps: u32, group: &str| {
            format!(
                "#EXT-X-STREAM-INF:BANDWIDTH={kbps}000,RESOLUTION=640x{height},\
                 CODECS=\"avc1.4d401e,mp4a.40.2\",AUDIO=\"{group}\"\nv{height}.m3u8\n"
            )
        };
        let tracks = track(lo) + &track(hi);
        format!("#EXTM3U\n{tracks}") + &video(360, 900, lo[0]) + &video(1080, 5000, hi[0])
    };
    let en = "NAME=\"English\"";
    let (stereo, surround) = (
        "NAME=\"English 128k\",CHANNELS=\"2\"",
        "NAME=\"English\",CHANNELS=\"6\"",
    );
    for (lo, hi, notes) in [
        // 48k may be a sampling rate.
        (
            ["lo", en, "audio_32k.m3u8"],
            ["hi", en, "audio_48k.m3u8"],
            ["English, 32 kbit/s", "English"],
        ),
        (
            ["audio-32k", en, "a.m3u8"],
            ["audio-48k", en, "b.m3u8"],
            ["English, 32 kbit/s", "English"],
        ),
        (
            ["lo", en, "audio_64k.m3u8"],
            ["hi", en, "audio_hq.m3u8"],
            ["English, 64 kbit/s", "English"],
        ),
        (
            ["lo", en, "mp4a/64000/a.m3u8"],
            ["hi", en, "mp4a/hq/a.m3u8"],
            ["English, 64 kbit/s", "English"],
        ),
        (
            ["lo", stereo, "a.m3u8"],
            ["hi", surround, "b.m3u8"],
            ["English 128k, stereo", "English, 5.1"],
        ),
    ] {
        // In either order.
        let text = master(lo, hi);
        let (first, second) = text.split_once("\n").expect("lines");
        let mut lines: Vec<_> = second.lines().collect();
        lines.swap(0, 1);
        let turned = format!("{first}\n{}\n", lines.join("\n"));
        for text in [text, turned] {
            let formats = hls(&text);
            let tracks = sounds(&formats);
            assert!(tracks.iter().all(|(_, rate, ..)| rate.is_none()));
            let got: Vec<_> = tracks.iter().map(|track| track.3).collect();
            assert_eq!(got, notes);
            let path = format!("/show/{}", hi[2]);
            for selector in ["ba", "bv+ba", "bv*+ba/b/bv", "ba[language=en]"] {
                let picked = Selector::parse(selector).expect("ok");
                let (Some(Selection::Single(sound)) | Some(Selection::Merge { audio: sound, .. })) =
                    picked.select(&formats, Some(60_000))
                else {
                    panic!("{selector}");
                };
                assert_eq!(sound.url.path(), path, "{selector}");
            }
        }
    }

    // Where both state one, it decides.
    let text = master(["lo", en, "audio_192k.m3u8"], ["hi", en, "audio_96k.m3u8"]);
    let formats = hls(&text);
    let rates: Vec<_> = sounds(&formats).iter().map(|track| track.1).collect();
    assert_eq!(rates, [Some(192), Some(96)]);
    let best = Selector::parse("ba").expect("ok");
    assert!(matches!(
        best.select(&formats, None),
        Some(Selection::Single(sound)) if sound.tbr_kbps == Some(192)
    ));
}

/// What the usual choices take from a playlist: the paths of the sound that
/// `ba` picks, and of what `bv*+ba/b` picks.
fn defaults(text: &str) -> (String, String) {
    let formats = hls(text);
    let path = |f: &Format| f.url.path().trim_start_matches("/show/").to_owned();
    let pick = |selector: &str| {
        let selector = Selector::parse(selector).expect("selector");
        match selector.select(&formats, Some(60_000)).expect("a choice") {
            Selection::Single(one) => path(one),
            Selection::Merge { video, audio } => format!("{} + {}", path(video), path(audio)),
        }
    };
    (pick("ba"), pick("bv*+ba/b"))
}

/// Two layouts where the rates the playlist itself states have to decide.
#[test]
fn a_rate_that_the_playlist_states_for_a_track_counts() {
    let track = |group: &str, attributes: &str, link: &str| {
        format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"{group}\",NAME=\"English\",LANGUAGE=\"en\",\
             AUTOSELECT=YES,{attributes},URI=\"{link}\"\n"
        )
    };
    let video = |height: u32, group: &str| {
        format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={height}0000,RESOLUTION=1280x{height},\
             CODECS=\"avc1.4d401e,mp4a.40.2\",AUDIO=\"{group}\"\nv{height}\n"
        )
    };
    let alone = |kbps: u32, more: &str, link: &str| {
        format!("#EXT-X-STREAM-INF:BANDWIDTH={kbps}000,CODECS=\"mp4a.40.2\"{more}\n{link}\n")
    };

    // The stereo track is also a variant of 128 kbit/s. The one in 5.1 states
    // no rate, and a third sound is there for slow connections only.
    let text = [
        "#EXTM3U\n".to_owned(),
        track("st", "DEFAULT=YES,CHANNELS=\"2\"", "stereo"),
        track("sur", "DEFAULT=YES,CHANNELS=\"6\"", "surround"),
        video(720, "st"),
        video(1080, "sur"),
        alone(128, ",AUDIO=\"st\"", "stereo"),
        alone(64, "", "fallback"),
    ]
    .concat();
    assert_eq!(
        defaults(&text),
        ("stereo".into(), "v1080 + stereo".into()),
        "{text}"
    );
    // It is no worse off when its rate is in its link.
    let text = text
        .replace("stereo", "audio_128k")
        .replace(&alone(128, ",AUDIO=\"st\"", "audio_128k"), "");
    assert_eq!(defaults(&text).0, "audio_128k", "{text}");

    // Only the low group is the default, and both tracks are variants too.
    let text = [
        "#EXTM3U\n".to_owned(),
        track("lo", "DEFAULT=YES", "low"),
        track("hi", "DEFAULT=NO", "high"),
        video(720, "lo"),
        video(1080, "hi"),
        alone(64, ",AUDIO=\"lo\"", "low"),
        alone(160, ",AUDIO=\"hi\"", "high"),
    ]
    .concat();
    assert_eq!(defaults(&text), ("high".into(), "v1080 + high".into()));
}

/// A dub or a comment has no better claim to be the default for a rate that a
/// variant of its own states, also where nothing recommends it less than the
/// main track.
#[test]
fn a_dub_or_a_comment_with_a_variant_of_its_own_is_not_the_default() {
    let track = |group: &str, name: &str, attributes: &str, link: &str| {
        format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"{group}\",NAME=\"{name}\",\
             {attributes},URI=\"{link}\"\n"
        )
    };
    let video = |height: u32, group: &str| {
        format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={height}0000,RESOLUTION=640x{height},\
             CODECS=\"avc1.64001e,mp4a.40.2\",AUDIO=\"{group}\"\nv{height}\n"
        )
    };
    let alone = |rate: u32, group: &str, link: &str| {
        format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={rate},CODECS=\"mp4a.40.2\",\
             AUDIO=\"{group}\"\n{link}\n"
        )
    };

    // What ffmpeg 8.1.1 writes for one video and two languages: each track is
    // the default, and each is a variant too.
    let every_default = |main: &str, other: &str| {
        [
            track(
                "group_aud",
                "audio_1",
                &format!("DEFAULT=YES{main}"),
                "out_1",
            ),
            track(
                "group_aud",
                "audio_2",
                &format!("DEFAULT=YES{other}"),
                "out_2",
            ),
            video(360, "group_aud"),
            alone(142_131, "group_aud", "out_1"),
            alone(157_034, "group_aud", "out_2"),
        ]
        .concat()
    };
    let (english, spanish) = (",LANGUAGE=\"eng\"", ",LANGUAGE=\"spa\"");
    // No track is the default.
    let no_default = [
        track("a", "English", "LANGUAGE=\"en\"", "en"),
        track("a", "Spanish", "LANGUAGE=\"es\"", "es"),
        video(720, "a"),
        alone(128_000, "a", "en"),
        alone(192_000, "a", "es"),
    ];
    // Two groups with a comment in each, and only the low one is the default.
    let comments = |of_main: &str, of_comment: &str| {
        let main = |default: &str| format!("LANGUAGE=\"en\",DEFAULT={default},{of_main}");
        let comment = format!("LANGUAGE=\"en\",{of_comment}");
        [
            track("lo", "English", &main("YES"), "lo"),
            track("lo", "Comment", &comment, "lo-c"),
            track("hi", "English", &main("NO"), "hi"),
            track("hi", "Comment", &comment, "hi-c"),
            video(720, "lo"),
            video(1080, "hi"),
            alone(64_000, "lo", "lo"),
            alone(64_300, "lo", "lo-c"),
            alone(160_000, "hi", "hi"),
            alone(161_200, "hi", "hi-c"),
        ]
        .concat()
    };
    // The same with no default, and the low main track is no variant.
    let not_all_stated = comments("AUTOSELECT=YES", "AUTOSELECT=YES")
        .replace("DEFAULT=YES", "DEFAULT=NO")
        .replace(&alone(64_000, "lo", "lo"), "");
    for (text, sound, video) in [
        (every_default(english, spanish), "out_1", "v360"),
        // The main track doesn't say its language.
        (every_default("", spanish), "out_1", "v360"),
        (no_default.concat(), "en", "v720"),
        (comments("AUTOSELECT=YES", "AUTOSELECT=NO"), "hi", "v1080"),
        // Only their order tells the two apart.
        (comments("AUTOSELECT=YES", "AUTOSELECT=YES"), "hi", "v1080"),
        (not_all_stated, "hi", "v1080"),
    ] {
        let want = (sound.to_owned(), format!("{video} + {sound}"));
        assert_eq!(defaults(&format!("#EXTM3U\n{text}")), want, "{text}");
    }

    // Whoever asks for the dub gets it, and its rate is in the note.
    let formats = hls(&format!("#EXTM3U\n{}", every_default(english, spanish)));
    let dub = Selector::parse("ba[language=spa]").expect("selector");
    let Some(Selection::Single(dub)) = dub.select(&formats, None) else {
        panic!("no dub");
    };
    assert_eq!(dub.url.path(), "/show/out_2");
    assert_eq!(dub.note.as_deref(), Some("audio_2, 157 kbit/s"));
}

/// A dub in two qualities, of which only the better one has more bits than the
/// main track: whoever asks for its language gets that one all the same.
#[test]
fn the_better_track_of_a_dub_is_the_one_for_its_language() {
    let mut text = "#EXTM3U\n".to_owned();
    for (group, height, rates) in [("lo", 360, [64, 66]), ("hi", 1080, [128, 131])] {
        for (language, rate) in ["en", "es"].into_iter().zip(rates) {
            text += &format!(
                "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"{group}\",NAME=\"{language}\",\
                 LANGUAGE=\"{language}\",DEFAULT=YES,URI=\"{group}-{language}\"\n\
                 #EXT-X-STREAM-INF:BANDWIDTH={rate}000,CODECS=\"mp4a.40.2\",\
                 AUDIO=\"{group}\"\n{group}-{language}\n"
            );
        }
        text += &format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={height}0000,RESOLUTION=640x{height},\
             CODECS=\"avc1.64001e,mp4a.40.2\",AUDIO=\"{group}\"\nv{height}\n"
        );
    }
    let formats = hls(&text);
    for (selector, want) in [
        ("ba", "/show/hi-en"),
        ("ba[language=en]", "/show/hi-en"),
        ("ba[language=es]", "/show/hi-es"),
    ] {
        let parsed = Selector::parse(selector).expect("selector");
        let Some(Selection::Single(sound)) = parsed.select(&formats, None) else {
            panic!("{selector}");
        };
        assert_eq!(sound.url.path(), want, "{selector}");
    }
    // Nor does it matter whether the main track says its language.
    let unsaid = hls(&text.replace("LANGUAGE=\"en\",", ""));
    let dub = Selector::parse("ba[language=es]").expect("selector");
    assert!(matches!(
        dub.select(&unsaid, None),
        Some(Selection::Single(sound)) if sound.url.path() == "/show/hi-es"
    ));

    let notes: Vec<_> = sounds(&formats).iter().map(|s| (s.1, s.3)).collect();
    assert_eq!(
        notes,
        [
            (None, "es, 66 kbit/s"),
            (Some(64), "en"),
            (None, "es, 131 kbit/s"),
            (Some(128), "en"),
        ]
    );
}

/// The lines that matter of six public example playlists: two from Unified
/// Streaming, three from Apple, one of Shaka Packager. Checked against the
/// whole ones on 2026-12-30.
#[test]
fn the_default_sound_of_public_playlists() {
    let track = |group: &str, name: &str, language: &str, more: &str, link: &str| {
        format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"{group}\",NAME=\"{name}\",\
             LANGUAGE=\"{language}\",AUTOSELECT=YES,{more},URI=\"{link}\"\n"
        )
    };
    let video = |rates: &str, codec: &str, group: &str, link: &str| {
        let group = match group {
            "" => String::new(),
            group => format!(",AUDIO=\"{group}\""),
        };
        format!(
            "#EXT-X-STREAM-INF:{rates},CODECS=\"avc1.640028,{codec}\",\
             RESOLUTION=1920x1080{group}\n{link}\n"
        )
    };
    let (stereo, six) = ("DEFAULT=YES,CHANNELS=\"2\"", "DEFAULT=YES,CHANNELS=\"6\"");

    let joined = [
        video(
            "BANDWIDTH=1727000",
            "mp4a.40.2",
            "",
            "audio=128002-video=1501000",
        ),
        video(
            "BANDWIDTH=2468000",
            "mp4a.40.2",
            "",
            "audio=128002-video=2200000",
        ),
        "#EXT-X-STREAM-INF:BANDWIDTH=68000,CODECS=\"mp4a.40.2\"\naudio=64008\n".into(),
        "#EXT-X-STREAM-INF:BANDWIDTH=136000,CODECS=\"mp4a.40.2\"\naudio=128002\n".into(),
    ];
    let languages = [
        track("audio-aacl-64", "English", "en", stereo, "eng=64008"),
        track(
            "audio-aacl-64",
            "Italian",
            "it",
            "CHANNELS=\"2\"",
            "ita=64008",
        ),
        video(
            "BANDWIDTH=2400000",
            "mp4a.40.2",
            "audio-aacl-64",
            "video=2200000",
        ),
    ];
    let three = |groups: [&str; 3]| {
        let [a, b, c] = groups;
        let one = |group: &str, more: &str, codec: &str, rate: u32| {
            let rates = format!("AVERAGE-BANDWIDTH={rate}000,BANDWIDTH=9873268");
            track(group, "English", "en-US", more, group) + &video(&rates, codec, group, "v9")
        };
        [
            one(a, stereo, "mp4a.40.2", 8053),
            one(b, six, "ac-3", 8275),
            one(c, six, "ec-3", 8082),
        ]
    };
    let atmos = [
        track("aache-44-64", "English", "en-US", stereo, "stereo64_audio"),
        track(
            "aaclc-48-160",
            "English",
            "en-US",
            stereo,
            "stereo160_audio",
        ),
        track(
            "ec3-48-768",
            "English",
            "en-US",
            "DEFAULT=YES,CHANNELS=\"16/JOC\"",
            "atmos",
        ),
        track(
            "ec3-48-768",
            "English (DVS)",
            "en-US",
            "CHANNELS=\"16/JOC\"",
            "dvs",
        ),
        video(
            "AVERAGE-BANDWIDTH=2193519,BANDWIDTH=3307941",
            "mp4a.40.5",
            "aache-44-64",
            "v2",
        ),
        video(
            "AVERAGE-BANDWIDTH=10194270,BANDWIDTH=17743300",
            "mp4a.40.2",
            "aaclc-48-160",
            "v10",
        ),
        video(
            "AVERAGE-BANDWIDTH=10803450,BANDWIDTH=18352480",
            "ec-3",
            "ec3-48-768",
            "v10",
        ),
    ];
    let one_group = [
        track(
            "default-audio-group",
            "stream_5",
            "en",
            stereo,
            "a-eng-0128k-aac-2c",
        ),
        track(
            "default-audio-group",
            "stream_4",
            "de",
            "CHANNELS=\"2\"",
            "a-deu-0128k-aac-2c",
        ),
        track(
            "default-audio-group",
            "stream_6",
            "en",
            "CHANNELS=\"6\"",
            "a-eng-0384k-aac-6c",
        )
        .replace("AUTOSELECT=YES,", ""),
        video(
            "BANDWIDTH=8062646,AVERAGE-BANDWIDTH=1824731",
            "mp4a.40.2",
            "default-audio-group",
            "v-1400k",
        ),
    ];
    for (text, sound, both) in [
        (
            joined.concat(),
            "audio=128002",
            "audio=128002-video=2200000",
        ),
        (languages.concat(), "eng=64008", "video=2200000 + eng=64008"),
        (three(["a1", "a2", "a3"]).concat(), "a2", "v9 + a2"),
        (
            three(["aud1", "aud2", "aud3"]).concat(),
            "aud2",
            "v9 + aud2",
        ),
        (atmos.concat(), "atmos", "v10 + atmos"),
        (
            one_group.concat(),
            "a-eng-0128k-aac-2c",
            "v-1400k + a-eng-0128k-aac-2c",
        ),
    ] {
        let want = (sound.to_owned(), both.to_owned());
        assert_eq!(defaults(&format!("#EXTM3U\n{text}")), want, "{text}");
    }
    // The video of the last one was made with 1400 kbit/s.
    let formats = hls(&format!("#EXTM3U\n{}", one_group.concat()));
    assert_eq!(by_id(&formats, "hls-1080p-1825").tbr_kbps, Some(1441));
}

#[test]
fn channels_of_a_dash_manifest() {
    let one = |id: &str, codec: &str, channels: &str| {
        format!(
            "<Representation id=\"{id}\" bandwidth=\"128000\" codecs=\"{codec}\">\
             <AudioChannelConfiguration \
             schemeIdUri=\"urn:mpeg:dash:23003:3:audio_channel_configuration:2011\" \
             value=\"{channels}\"/><BaseURL>f</BaseURL></Representation>"
        )
    };
    let tracks = one("1", "mp4a.40.2", "2") + &one("2", "ac-3", "6") + &one("3", "ec-3", "6");
    let formats = dash(&mpd(&[set("audio/mp4", &tracks)]));
    assert_eq!(
        sounds(&formats),
        [
            ("dash-3", Some(128), "ec-3", "5.1, E-AC-3"),
            ("dash-2", Some(128), "ac-3", "5.1, AC-3"),
            ("dash-1", Some(128), "mp4a.40.2", "stereo"),
        ]
    );
}

#[test]
fn ids_do_not_depend_on_the_links() {
    for (one, other) in [
        (hls(&master("sig=abc&e=1")), hls(&master("sig=xyz&e=2"))),
        (dash(&five("sig=abc")), dash(&five("sig=xyz"))),
    ] {
        assert_eq!(ids(&one), ids(&other));
        let unique: HashSet<_> = ids(&one).into_iter().collect();
        assert_eq!(unique.len(), one.len());
    }
}

#[test]
fn only_what_is_in_every_period() {
    let video = |ids: &[&str]| {
        let all: String = ids.iter().map(|id| representation(id, "")).collect();
        set("video/mp4", &all)
    };
    let main = video(&["both", "main", "twice", "dark"]);
    let protected = set(
        "video/mp4",
        &(WIDEVINE.to_owned() + &representation("dark", "")),
    );
    let advert = video(&["advert", "twice", "both", "twice"]) + &protected;
    assert_eq!(ids(&dash(&mpd(&[main.clone(), advert]))), ["dash-both"]);
    // An id that stands for two is no answer in one period either.
    assert_eq!(ids(&dash(&mpd(&[video(&["a", "b", "a"])]))), ["dash-b"]);
    assert!(dash(&mpd(&[main, String::new()])).is_empty());
}

#[test]
fn a_clear_encoding_beside_a_protected_one_in_the_same_set() {
    let protected =
        representation("dark", "").replace("<BaseURL>", &format!("{WIDEVINE}<BaseURL>"));
    let both = set("video/mp4", &(protected + &representation("clear", "")));
    assert_eq!(ids(&dash(&mpd(&[both]))), ["dash-clear"]);
}

#[test]
fn sound_of_a_protected_picture() {
    let trick =
        r#"<EssentialProperty schemeIdUri="http://dashif.org/guidelines/trickmode" value="1"/>"#;
    let one = |id: &str| representation(id, "");
    let clear = |id: &str| set("video/mp4", &one(id));
    let dark = |id: &str| set("video/mp4", &(WIDEVINE.to_owned() + &one(id)));
    let sound = set("audio/mp4", &one("a"));
    let dark_sound = set("audio/mp4", &(WIDEVINE.to_owned() + &one("b")));
    for (periods, want) in [
        // Every picture is protected, in one set or several.
        (vec![dark("hd") + &sound], &[][..]),
        (vec![dark("hd") + &dark("sd") + &sound], &[]),
        (
            vec![dark("hd") + &sound + &clear("sd")],
            &["dash-sd", "dash-a"],
        ),
        // An advert in the clear before the film.
        (vec![clear("ad") + &sound, dark("hd") + &sound], &[]),
        // Key frames for seeking are no picture to offer.
        (
            vec![dark("hd") + &set("video/mp4", &(trick.to_owned() + &one("k"))) + &sound],
            &[],
        ),
        // The protection of sound says nothing about other sound.
        (vec![dark_sound.clone() + &sound], &["dash-a"]),
        (vec![clear("sd") + &dark_sound], &["dash-sd"]),
    ] {
        assert_eq!(ids(&dash(&mpd(&periods))), want, "{periods:?}");
    }
}

#[test]
fn an_id_that_means_something_else_in_another_period() {
    let avc = r#"codecs="avc1.64001f""#;
    let first = set(
        "video/mp4",
        &(representation("1", avc) + &representation("2", avc) + &representation("4", avc)),
    ) + &set("audio/mp4", &representation("3", ""));
    let second = set("audio/mp4", &(representation("1", "") + &representation("3", "")))
        // It does not say what is in it, so it may be the same.
        + &set("video/mp4", &representation("2", ""))
        // Here the sound is in the same stream as the picture.
        + &set("video/mp4", &representation("4", r#"codecs="avc1.64001f,mp4a.40.2""#));
    let formats = dash(&mpd(&[first.clone(), second.clone()]));
    assert_eq!(ids(&formats), ["dash-2", "dash-3"]);
    assert_eq!(ids(&dash(&mpd(&[second, first]))), ["dash-2", "dash-3"]);
}

#[test]
fn representations_that_are_not_for_playing() {
    let trick =
        r#"<EssentialProperty schemeIdUri="http://dashif.org/guidelines/trickmode" value="1"/>"#;
    let text = mpd(&[[
        set(
            "video/mp4",
            &(trick.to_owned() + &representation("keys", "")),
        ),
        set(
            "image/jpeg",
            &representation("thumbs", r#"width="1" height="1""#),
        ),
        set("text/vtt", &representation("text", "")),
        set(
            "application/mp4",
            &representation("ttml", r#"codecs="stpp""#),
        ),
        set("video/mp4", &representation("base", "")),
        set(
            "video/mp4",
            &representation("more", r#"dependencyId="base""#),
        ),
        set(
            "video/mp4",
            "<Representation><BaseURL>f</BaseURL></Representation>",
        ),
        set("video/mp4", &representation(&"x".repeat(5000), "")),
        // Sizes as some sites write them.
        set(
            "audio/mp4",
            &representation("sized", r#"FBContentLength="4321""#),
        ),
    ]
    .concat()]);
    let formats = dash(&text);
    assert_eq!(ids(&formats), ["dash-base", "dash-sized"]);
    assert_eq!(formats[0].kind, FormatKind::VideoOnly, "the sound is apart");
    assert_eq!(formats[1].filesize, Some(4321));

    let alone = dash(&mpd(&[set("video/webm", &representation("v", ""))]));
    assert_eq!(
        (alone[0].kind, alone[0].ext.as_str()),
        (FormatKind::Muxed, "webm")
    );
}

#[test]
fn hostile_manifests_stay_small_and_clean() {
    // 5000 qualities, worst first and in no order, and 300 sound tracks.
    let mut text = String::from("#EXTM3U\n");
    for n in 0..300 {
        text += &format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"{n}\",DEFAULT={},URI=\"a{n}\"\n",
            if n == 7 { "YES" } else { "NO" }
        );
    }
    for n in 0..5000 {
        let kbps = (n * 7919) % 5000 + 1;
        text += &format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={kbps}000,RESOLUTION=1280x720,AUDIO=\"a\"\nv{n}\n"
        );
    }
    let formats = hls(&text);
    assert_eq!(formats.len(), MAX_FORMATS);
    let (video, sound): (Vec<_>, Vec<_>) = formats.iter().partition(|f| f.kind.has_video());
    assert_eq!((video.len(), sound.len()), (100, 100));
    let rates: Vec<_> = video.iter().filter_map(|f| f.tbr_kbps).collect();
    assert_eq!(rates, (4901..=5000).collect::<Vec<_>>(), "the best ones");
    assert_eq!(sound[99].note.as_deref(), Some("7"), "the default is kept");

    let only_video: String = text
        .lines()
        .filter(|l| !l.contains("TYPE=AUDIO"))
        .fold(String::new(), |all, line| all + line + "\n");
    assert_eq!(hls(&only_video).len(), MAX_FORMATS);

    let all: String = (0..5000)
        .map(|n| representation(&n.to_string(), ""))
        .collect();
    assert_eq!(dash(&mpd(&[set("video/mp4", &all)])).len(), MAX_FORMATS);

    // Names that would write over a terminal, or fill it.
    let long = "n".repeat(100_000);
    let nasty = "\u{1b}[2J\u{7}En\u{0}gl\u{202e}ish\u{85}";
    let text = format!(
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"{nasty}\",LANGUAGE=\"e\u{1b}n\",URI=\"1\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"{long}\",LANGUAGE=\"{long}\",URI=\"2\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1,CODECS=\"avc1.\u{1b}{long}\",AUDIO=\"a\"\nv\n"
    );
    let mut formats = hls(&text);
    let set = format!(
        "<AdaptationSet mimeType=\"audio/mp4\" lang=\"e&#x85;n{}\"><Label>a&#x202e;b&#x9b;c{long}</Label>{}</AdaptationSet>",
        "g".repeat(1000),
        representation("a&#x85;\u{202e}é", "")
    );
    formats.extend(dash(&mpd(&[set])));
    assert_eq!(formats.len(), 4);
    for f in &formats {
        assert!(f.id.chars().count() <= 64 + "hls-audio-".len(), "{}", f.id);
        let shown = [&f.language, &f.note, &f.vcodec, &f.acodec];
        for text in shown.into_iter().flatten().chain([&f.id]) {
            assert!(text.chars().count() <= 74, "{text}");
            assert!(
                !text.contains(|c: char| c.is_control() || c == '\u{202e}'),
                "{text:?}"
            );
        }
        let shown = shown.into_iter().flatten();
        assert!(shown.clone().all(|text| text.chars().count() <= 64));
        assert!(f.id.is_ascii(), "{}", f.id);
    }
}

#[tokio::test]
async fn reading_a_manifest() {
    let sound = set("audio/mp4", &representation("a", ""));
    let video = set("video/mp4", &representation("v", ""));
    let dark = set(
        "video/mp4",
        &(WIDEVINE.to_owned() + &representation("d", "")),
    );
    let live = mpd(std::slice::from_ref(&video)).replace("static", "dynamic");
    let server = serve_pages_logged(vec![
        Page::new("/master.m3u8", HLS, master("s=1")),
        Page::new("/360/index.m3u8?s=1", HLS, quality("") + "#EXT-X-ENDLIST\n"),
        Page::new("/live.m3u8", HLS, quality("")),
        Page::new(
            "/key.m3u8",
            HLS,
            quality(&format!("#EXT-X-KEY:{FAIRPLAY}\n")),
        ),
        Page::new(
            "/session.m3u8",
            HLS,
            master("").replacen('\n', &format!("\n#EXT-X-SESSION-KEY:{FAIRPLAY}\n"), 1),
        ),
        Page::new(
            "/variant.m3u8",
            HLS,
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nkey.m3u8\n",
        ),
        Page::new(
            "/nested.m3u8",
            HLS,
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nsession.m3u8\n",
        ),
        Page::new("/five.mpd", DASH, five("")),
        Page::new("/live.mpd", DASH, live),
        Page::new("/dark.mpd", DASH, mpd(std::slice::from_ref(&dark))),
        Page::new("/mixed.mpd", DASH, mpd(&[dark + &sound])),
        Page::new(
            "/text.mpd",
            DASH,
            mpd(&[set("text/vtt", &representation("t", ""))]),
        ),
        Page::new("/page", "text/html", "<html></html>"),
    ])
    .await;
    let cx = cx();
    let headers = [("Referer".to_owned(), "https://site.test/".to_owned())];
    let read = async |path: &str| read(&cx, &url(&server, path), &headers).await;

    let offer = read("/master.m3u8").await.expect("master");
    assert_eq!(offer.formats.len(), 6);
    assert_eq!((offer.duration_ms, offer.is_live), (Some(10_500), false));
    // The master, and its first variant for what the master leaves out.
    assert_eq!(paths(&server), ["/master.m3u8", "/360/index.m3u8?s=1"]);
    for asked in server.request_log.lock().expect("log").iter() {
        assert_eq!(asked.header("referer"), Some("https://site.test/"));
    }

    let offer = read("/live.m3u8").await.expect("media playlist");
    assert_eq!((offer.duration_ms, offer.is_live), (None, true));
    let [f] = offer.formats.as_slice() else {
        panic!("{offer:?}");
    };
    assert_eq!((f.id.as_str(), f.ext.as_str()), ("hls", "mp4"));
    assert_eq!((f.kind, f.protocol), (FormatKind::Muxed, Protocol::Hls));
    assert_eq!(f.url, url(&server, "/live.m3u8"));

    let offer = read("/five.mpd").await.expect("dash");
    assert_eq!(offer.formats.len(), 5);
    assert_eq!((offer.duration_ms, offer.is_live), (Some(10_000), false));
    let offer = read("/live.mpd").await.expect("dash");
    assert_eq!((offer.duration_ms, offer.is_live), (None, true));

    // Protection: all of it, or a part.
    for path in [
        "/key.m3u8",
        "/session.m3u8",
        "/variant.m3u8",
        "/nested.m3u8",
        "/dark.mpd",
        "/mixed.mpd",
    ] {
        let got = read(path).await;
        assert!(matches!(got, Err(ExtractError::Drm)), "{path}: {got:?}");
    }

    for path in ["/page", "/text.mpd"] {
        let got = read(path).await;
        assert!(
            matches!(got, Err(ExtractError::NoMedia(_))),
            "{path}: {got:?}"
        );
    }
    let got = read("/gone.m3u8").await;
    assert!(matches!(got, Err(ExtractError::Net(_))), "{got:?}");
}

/// Radio and podcasts mostly: the pieces are AAC or MP3 as it is, and nobody
/// says so but their names.
#[tokio::test]
async fn sound_without_a_container_is_sound() {
    const HLS: &str = "application/vnd.apple.mpegurl";
    let pieces = |ext: &str| {
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n0.{ext}?s=1\n\
             #EXTINF:2,\n1.{ext}\n#EXT-X-ENDLIST\n"
        )
    };
    let variants = |more: &str| {
        format!(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=64000\n/aac.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=900000{more}\n/more.m3u8\n"
        )
    };
    let raw = |mime: &str| set(mime, &representation("a", "bandwidth='64000'"));
    let server = serve_pages_logged(vec![
        Page::new("/aac.m3u8", HLS, pieces("aac")),
        Page::new("/mp3.m3u8", HLS, pieces("mp3")),
        Page::new("/ec3.m3u8", HLS, pieces("ec3")),
        Page::new("/radio.m3u8", HLS, variants("")),
        Page::new("/film.m3u8", HLS, variants(",RESOLUTION=640x360")),
        Page::new("/aac.mpd", "application/dash+xml", mpd(&[raw("audio/aac")])),
        Page::new(
            "/mp3.mpd",
            "application/dash+xml",
            mpd(&[raw("audio/mpeg")]),
        ),
        Page::new(
            "/watch",
            "text/html",
            "<title>Radio</title><video src='/mp3.m3u8'></video>",
        ),
    ])
    .await;
    let cx = cx();
    let (aac, mp3) = (("aac", "m4a"), ("mp3", "mp3"));
    for (path, sounds, videos) in [
        ("/aac.m3u8", &[("hls", aac)][..], 0),
        ("/mp3.m3u8", &[("hls", mp3)], 0),
        ("/ec3.m3u8", &[("hls", ("ec-3", "m4a"))], 0),
        ("/radio.m3u8", &[("hls-64", aac), ("hls-900", aac)], 0),
        ("/film.m3u8", &[("hls-64", aac)], 1),
        ("/aac.mpd", &[("dash-a", aac)], 0),
        ("/mp3.mpd", &[("dash-a", mp3)], 0),
    ] {
        let offer = read(&cx, &url(&server, path), &[]).await.expect(path);
        let (video, sound) = offer.formats.split_at(videos);
        assert!(video.iter().all(|f| f.kind == FormatKind::Muxed), "{path}");
        assert!(sound.iter().all(|f| f.kind == FormatKind::AudioOnly));
        let sound: Vec<_> = sound
            .iter()
            .map(|f| (f.id.as_str(), (f.acodec.as_deref().unwrap_or(""), &*f.ext)))
            .collect();
        assert_eq!(sound, sounds, "{path}");
    }

    let info = page(&server).await.expect("a page");
    let [f] = info.formats.as_slice() else {
        panic!("{info:?}");
    };
    assert_eq!((f.kind, &*f.ext), (FormatKind::AudioOnly, "mp3"));
}

#[tokio::test]
async fn a_page_with_streams() {
    let markup = r#"<title>Show</title>
        <video src="/720/index.m3u8?s=1">
        <source src="/master.m3u8"><source src="/master.m3u8">
        <source src="/five.mpd"><source src="/clip.mp4">
        <source src="/copy.m3u8"><source src="/360/index.m3u8?s=1"></video>"#;
    let recorded = || quality("") + "#EXT-X-ENDLIST\n";
    let pages = vec![
        Page::new("/watch", "text/html", markup),
        Page::new("/master.m3u8", HLS, master("s=1")),
        Page::new("/copy.m3u8", HLS, master("s=2")),
        Page::new("/360/index.m3u8?s=1", HLS, recorded()),
        Page::new("/360/index.m3u8?s=2", HLS, recorded()),
        Page::new("/720/index.m3u8?s=1", HLS, recorded()),
        Page::new("/five.mpd", DASH, five("")),
    ];
    let server = serve_pages_logged(pages).await;
    let info = page(&server).await.expect("media");

    // Every playlist is asked for once: the manifests, and the first quality
    // of each master for its keys.
    assert_eq!(
        paths(&server),
        [
            "/watch",
            "/720/index.m3u8?s=1",
            "/master.m3u8",
            "/360/index.m3u8?s=1",
            "/five.mpd",
            "/copy.m3u8",
            "/360/index.m3u8?s=2",
        ]
    );
    let unique: HashSet<_> = ids(&info.formats).into_iter().collect();
    assert_eq!(unique.len(), info.formats.len());
    assert_eq!(
        info.formats.len(),
        6 + 5 + 1 + 6,
        "{:?}",
        ids(&info.formats)
    );
    assert_eq!(
        by_id(&info.formats, "html-3").url,
        url(&server, "/clip.mp4")
    );
    assert_eq!((info.duration_ms, info.is_live), (Some(10_500), false));
    let again = page(&server).await.expect("media");
    assert_eq!(again, info);
}

/// A video whose sound is a track of its own says so, whatever it is listed
/// in. One with its sound in it does not.
#[tokio::test]
async fn a_video_without_sound_says_so() {
    let joined = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,\
        CODECS=\"avc1.4d401e,mp4a.40.2\"\nlow.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\nhigh.m3u8\n";
    let whole = set(
        "video/mp4",
        &representation("v", r#"bandwidth="800000" codecs="avc1.4d401e,mp4a.40.2""#),
    );
    for (manifest, kind, text, silent, with_sound) in [
        ("/apart.m3u8", HLS, master("s=1"), 4, 0),
        ("/joined.m3u8", HLS, joined.to_owned(), 0, 2),
        ("/apart.mpd", DASH, five(""), 3, 0),
        ("/joined.mpd", DASH, mpd(&[whole]), 0, 1),
    ] {
        let markup = format!("<title>Show</title><video src=\"{manifest}\"></video>");
        let server = serve_pages_logged(vec![
            Page::new("/watch", "text/html", markup),
            Page::new(manifest, kind, text),
        ])
        .await;
        let info = page(&server).await.expect("media");
        let mut found = (0, 0);
        for f in &info.formats {
            let says_so = is_noted(f, NO_SOUND);
            assert_eq!(says_so, f.kind == FormatKind::VideoOnly, "{f:?}");
            found.0 += usize::from(says_so);
            found.1 += usize::from(f.kind == FormatKind::Muxed);
        }
        assert_eq!(found, (silent, with_sound), "{manifest}");
    }
}

#[tokio::test]
async fn a_playlist_is_asked_for_once_in_any_order() {
    let master = |variant: &str| {
        format!(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000\n{variant}\n\
             #EXT-X-STREAM-INF:BANDWIDTH=2000000\nhigh.m3u8\n"
        )
    };
    let pages = || {
        vec![
            Page::new("/m.m3u8", HLS, master("q.m3u8")),
            Page::new("/same.m3u8", HLS, master("q.m3u8")),
            Page::new("/q.m3u8", HLS, quality("") + "#EXT-X-ENDLIST\n"),
            Page::new("/dark.m3u8", HLS, master("key.m3u8")),
            Page::new(
                "/key.m3u8",
                HLS,
                quality(&format!("#EXT-X-KEY:{FAIRPLAY}\n")),
            ),
            Page::new("/lost.m3u8", HLS, master("gone.m3u8")),
        ]
    };
    // What the page names, what is asked for, and how many formats come out.
    for (named, asked, formats) in [
        (&["q", "m"][..], &["q", "m"][..], Some(2)),
        (&["m", "q"], &["m", "q"], Some(2)),
        (&["m", "same"], &["m", "q", "same"], Some(2)),
        (&["key", "dark"], &["key", "dark"], None),
        (&["dark", "key"], &["dark", "key"], None),
        (&["gone", "lost"], &["gone", "lost"], Some(2)),
    ] {
        let tags = named
            .iter()
            .map(|name| format!("<video src=\"/{name}.m3u8\"></video>"));
        let mut pages = pages();
        pages.push(Page::new("/watch", "text/html", tags.collect::<String>()));
        let server = serve_pages_logged(pages).await;
        let got = page(&server).await;

        let mut want = vec!["/watch".to_owned()];
        want.extend(asked.iter().map(|name| format!("/{name}.m3u8")));
        assert_eq!(paths(&server), want, "{named:?}");
        match (got, formats) {
            (Ok(info), Some(count)) => {
                assert_eq!(info.formats.len(), count, "{named:?}");
                let known = (!named.contains(&"lost")).then_some(10_500);
                assert_eq!(info.duration_ms, known, "{named:?}");
            }
            (Err(ExtractError::Drm), None) => {}
            (got, _) => panic!("{named:?}: {got:?}"),
        }
    }
}

#[tokio::test]
async fn absurd_durations_are_unknown() {
    let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000\nlong.m3u8\n";
    let long = "#EXTM3U\n#EXTINF:99999999999999999999,\na.ts\n#EXT-X-ENDLIST\n";
    let fast = set(
        "video/mp4",
        &representation("v", r#"bandwidth="4000000000""#),
    );
    let endless = mpd(&[fast]).replacen(
        "<MPD ",
        r#"<MPD mediaPresentationDuration="PT9000000000000000S" "#,
        1,
    );
    let ld = r#"<script type="application/ld+json">{"@type":"VideoObject",
        "duration":"PT99999999999999999999S"}</script>"#;
    let og = r#"<meta property="og:video:duration" content="18446744073709551615">"#;
    let ordinary = master.replace("long", "short");
    for (hint, link, want) in [
        ("", "/master.m3u8", None),
        ("", "/endless.mpd", None),
        (ld, "/ordinary.m3u8", Some(10_500)),
        (og, "/ordinary.m3u8", Some(10_500)),
        (ld, "/master.m3u8", None),
    ] {
        let server = serve_pages_logged(vec![
            Page::new(
                "/watch",
                "text/html",
                format!("{hint}<video src=\"{link}\"></video>"),
            ),
            Page::new("/master.m3u8", HLS, master),
            Page::new("/ordinary.m3u8", HLS, ordinary.clone()),
            Page::new("/long.m3u8", HLS, long),
            Page::new("/short.m3u8", HLS, quality("") + "#EXT-X-ENDLIST\n"),
            Page::new("/endless.mpd", DASH, endless.clone()),
        ])
        .await;
        let info = page(&server).await.expect("media");
        assert_eq!(info.duration_ms, want, "{hint}{link}");
        let [f] = info.formats.as_slice() else {
            panic!("{:?}", info.formats);
        };
        assert!(f.tbr_kbps.is_some(), "a bitrate to work a size out from");
        assert_eq!(
            f.estimated_size(info.duration_ms),
            want.map(|_| 1_312_500),
            "{hint}{link}"
        );
    }
}

#[tokio::test]
async fn live_is_said_only_when_everything_is() {
    for (markup, live) in [
        (r#"<video src="/live.m3u8"></video>"#, true),
        (
            r#"<video src="/live.m3u8"><source src="/a.mp4"></video>"#,
            false,
        ),
    ] {
        let server = serve_pages_logged(vec![
            Page::new("/watch", "text/html", markup),
            Page::new("/live.m3u8", HLS, quality("")),
        ])
        .await;
        let info = page(&server).await.expect("media");
        assert_eq!(info.is_live, live);
        // One quality: the entry the page gave it.
        assert_eq!(by_id(&info.formats, "html-0").ext, "mp4");
    }
}

#[tokio::test]
async fn players_that_turn_out_to_show_one_video() {
    let recorded = || quality("") + "#EXT-X-ENDLIST\n";
    let signed = |s: &str| {
        vec![
            Page::new(&format!("/360/index.m3u8?s={s}"), HLS, recorded()),
            Page::new(&format!("/720/index.m3u8?s={s}"), HLS, recorded()),
        ]
    };
    // One quality, then the master that lists it, then another of them; and
    // beside them another video.
    let markup = r#"<title>Show</title>
        <video title="First part" src="/720/index.m3u8?s=1"></video>
        <video title="The same" src="/master.m3u8"></video>
        <video src="/360/index.m3u8?s=1"><source src="/first.mp4"></video>
        <video src="/five.mpd"></video>"#;
    let mut pages = signed("1");
    pages.extend([
        Page::new("/watch", "text/html", markup),
        Page::new("/master.m3u8", HLS, master("s=1")),
        Page::new("/five.mpd", DASH, five("")),
    ]);
    let server = serve_pages_logged(pages).await;
    let got = Generic.extract(&cx(), &url(&server, "/watch")).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a playlist, got {got:?}");
    };
    let entries: Vec<_> = list
        .entries
        .iter()
        .map(|entry| match entry {
            PlaylistEntry::Media(info) => (info.title.as_str(), ids(&info.formats)),
            other => panic!("{other:?}"),
        })
        .collect();
    let mut first = vec!["html-1".to_owned()];
    first.extend(ids(&hls(&master(""))).iter().map(|id| id.to_string()));
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, "First part");
    assert_eq!(entries[0].1, first);
    assert_eq!(entries[1], ("Show (4)", ids(&dash(&five("")))));
    // Nothing is asked for twice.
    assert_eq!(
        paths(&server),
        [
            "/watch",
            "/720/index.m3u8?s=1",
            "/master.m3u8",
            "/360/index.m3u8?s=1",
            "/five.mpd",
        ]
    );

    // With nothing beside them the page has one video, and its name, in
    // whichever order they come.
    let (hd, sd, all) = (
        r#"<video src="/720/index.m3u8?s=1"></video>"#,
        r#"<video src="/360/index.m3u8?s=1"></video>"#,
        r#"<video src="/master.m3u8"></video>"#,
    );
    for players in [
        vec![hd, all],
        vec![all, hd, sd],
        vec![hd, all, sd],
        vec![hd, sd, all],
        vec![sd, hd, all, sd],
    ] {
        let markup = format!("<title>Show</title>{}", players.concat());
        let mut pages = signed("1");
        pages.extend([
            Page::new("/watch", "text/html", markup),
            Page::new("/master.m3u8", HLS, master("s=1")),
        ]);
        let server = serve_pages_logged(pages).await;
        let info = page(&server).await.expect("media");
        assert_eq!(info.title, "Show");
        assert_eq!(ids(&info.formats), ids(&hls(&master(""))), "{players:?}");
        assert_eq!(info.duration_ms, Some(10_500));
    }

    // Others keep their places when some are joined over them.
    let markup = format!(r#"<title>Show</title>{hd}<video src="/a.mp4"></video>{sd}{all}"#);
    let mut pages = signed("1");
    pages.extend([
        Page::new("/watch", "text/html", markup),
        Page::new("/master.m3u8", HLS, master("s=1")),
    ]);
    let server = serve_pages_logged(pages).await;
    let got = Generic.extract(&cx(), &url(&server, "/watch")).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a playlist, got {got:?}");
    };
    let titles: Vec<_> = list
        .entries
        .iter()
        .map(|entry| match entry {
            PlaylistEntry::Media(info) => (info.title.as_str(), info.formats.len()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(titles, [("Show (1)", 6), ("Show (2)", 1)]);
}
