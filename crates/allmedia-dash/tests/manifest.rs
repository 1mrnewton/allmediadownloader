//! What a manifest says about its streams: periods, sets and encodings.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use allmedia_dash::{AdaptationSet, ContentType, FrameRate, Manifest, Url, parse};

fn read(text: &str) -> Manifest {
    parse(
        text,
        &Url::parse("https://media.example/show/m.mpd").unwrap(),
    )
    .unwrap()
}

/// The one set of a manifest, with these attributes and this content. Its
/// encodings get their links from the manifest.
fn set(attributes: &str, content: &str) -> AdaptationSet {
    let text = format!(
        "<MPD><BaseURL>v.mp4</BaseURL><Period>\
         <AdaptationSet {attributes}>{content}</AdaptationSet></Period></MPD>"
    );
    read(&text).periods.remove(0).adaptation_sets.remove(0)
}

fn seconds(seconds: u64) -> Option<Duration> {
    Some(Duration::from_secs(seconds))
}

#[test]
fn a_recorded_manifest() {
    let manifest = read(include_str!("manifests/number.mpd"));
    assert!(!manifest.is_live());
    assert_eq!(manifest.duration, Some(Duration::from_millis(63_500)));
    let period = &manifest.periods[0];
    assert_eq!(period.id.as_deref(), Some("main"));
    assert_eq!(period.start, seconds(0));
    assert_eq!(period.duration, manifest.duration);

    let [video, audio] = period.adaptation_sets.as_slice() else {
        panic!("expected two sets");
    };
    assert_eq!(video.id.as_deref(), Some("1"));
    assert_eq!(video.content_type, Some(ContentType::Video));
    assert_eq!(video.roles, ["main"]);
    assert_eq!(video.language, None);
    let best = &video.representations[0];
    assert_eq!(best.id.as_deref(), Some("v1080"));
    assert_eq!(best.bandwidth, Some(5_200_000));
    assert_eq!((best.width, best.height), (Some(1920), Some(1080)));
    assert_eq!(best.codecs, ["avc1.640028"]);
    assert_eq!(best.mime_type.as_deref(), Some("video/mp4"));
    let rate = best.frame_rate.unwrap();
    assert_eq!((rate.numerator, rate.denominator), (30_000, 1001));
    assert!((rate.as_f64() - 29.97).abs() < 0.001);

    assert_eq!(audio.language.as_deref(), Some("ak"));
    assert_eq!(audio.label.as_deref(), Some("Akan"));
    let sound = &audio.representations[0];
    assert_eq!(sound.audio_sampling_rate, Some(48_000));
    assert_eq!(sound.channels, Some(2));
    assert_eq!(sound.content_type, Some(ContentType::Audio));
}

#[test]
fn a_live_manifest_says_so() {
    let manifest = read(include_str!("manifests/live.mpd"));
    assert!(manifest.is_live());
    assert_eq!(manifest.duration, None);
    assert_eq!(manifest.minimum_update_period, seconds(2));
    assert_eq!(manifest.time_shift_buffer_depth, seconds(60));
    assert_eq!(
        manifest.availability_start_time.as_deref(),
        Some("2026-12-01T18:00:00Z")
    );
    assert_eq!(manifest.periods[0].start, seconds(0));
    assert_eq!(manifest.periods[0].duration, None);
}

#[test]
fn a_type_that_is_missing_or_unknown_is_a_recording() {
    for (attribute, live) in [
        ("", false),
        ("type='static'", false),
        ("type='other'", false),
        ("type='Dynamic'", true),
    ] {
        let manifest = read(&format!("<MPD {attribute}><Period/></MPD>"));
        assert_eq!(manifest.is_live(), live, "{attribute}");
    }
}

#[test]
fn periods_follow_each_other() {
    let times = |mpd: &str, periods: &[&str]| -> Vec<_> {
        let periods: String = periods
            .iter()
            .map(|attributes| format!("<Period {attributes}/>"))
            .collect();
        let manifest = read(&format!("<MPD {mpd}>{periods}</MPD>"));
        let periods = manifest.periods.iter();
        periods
            .map(|period| (period.start, period.duration))
            .collect()
    };
    let whole = "mediaPresentationDuration='PT100S'";
    // By their starts, by their durations, and mixed.
    assert_eq!(
        times(whole, &["", "start='PT30S'", "start='PT45S'"]),
        [
            (seconds(0), seconds(30)),
            (seconds(30), seconds(15)),
            (seconds(45), seconds(55))
        ]
    );
    assert_eq!(
        times(whole, &["duration='PT30S'", "duration='PT15S'", ""]),
        [
            (seconds(0), seconds(30)),
            (seconds(30), seconds(15)),
            (seconds(45), seconds(55))
        ]
    );
    // Its own word comes before what the next one or the whole says.
    assert_eq!(
        times(
            whole,
            &["duration='PT20S'", "start='PT30S' duration='PT5S'"]
        ),
        [(seconds(0), seconds(20)), (seconds(30), seconds(5))]
    );
    // What is not known is not made up.
    assert_eq!(
        times("", &["", "", "start='PT9S'"]),
        [(seconds(0), None), (None, None), (seconds(9), None),]
    );
    assert_eq!(times("type='dynamic'", &["", ""]), [(None, None); 2]);
    assert_eq!(
        times(whole, &["start='PT50S'", "start='PT10S'"]),
        [(seconds(50), None), (seconds(10), seconds(90))]
    );
}

#[test]
fn an_encoding_takes_from_its_set_what_it_does_not_say() {
    let set = set(
        "mimeType='video/webm' codecs='vp9' width='640' height='360' frameRate='25' lang='en'",
        "<AudioChannelConfiguration schemeIdUri='urn:mpeg:dash:23003:3:audio_channel_configuration:2011' value='6'/>\
         <Representation id='a'/>\
         <Representation id='b' mimeType='video/mp4' codecs='avc1.4d401e, mp4a.40.2' width='1280' height='720' frameRate='50'>\
         <AudioChannelConfiguration schemeIdUri='urn:mpeg:dash:23003:3:audio_channel_configuration:2011' value='2'/>\
         </Representation>",
    );
    let [a, b] = set.representations.as_slice() else {
        panic!("expected two encodings");
    };
    assert_eq!(a.mime_type.as_deref(), Some("video/webm"));
    assert_eq!(a.codecs, ["vp9"]);
    assert_eq!((a.width, a.height), (Some(640), Some(360)));
    assert_eq!(a.channels, Some(6));
    assert_eq!(a.bandwidth, None);
    assert_eq!(b.mime_type.as_deref(), Some("video/mp4"));
    assert_eq!(b.codecs, ["avc1.4d401e", "mp4a.40.2"]);
    assert_eq!((b.width, b.height), (Some(1280), Some(720)));
    assert_eq!(b.channels, Some(2));
    let fifty = FrameRate {
        numerator: 50,
        denominator: 1,
    };
    assert_eq!(b.frame_rate, Some(fifty));
}

#[test]
fn descriptive_values_that_make_no_sense_are_absent() {
    let set = set(
        "",
        "<Representation bandwidth='fast' width='-1' height='99999999999' frameRate='1/0' \
         audioSamplingRate='44100 48000' codecs=' , ' mimeType='' FBContentLength='big'>\
         <AudioChannelConfiguration schemeIdUri='urn:example' value='2'/>\
         </Representation>",
    );
    let encoding = &set.representations[0];
    assert_eq!(encoding.id, None);
    assert_eq!(encoding.bandwidth, None);
    assert_eq!((encoding.width, encoding.height), (None, None));
    assert_eq!(encoding.frame_rate, None);
    assert_eq!(encoding.audio_sampling_rate, None);
    assert!(encoding.codecs.is_empty());
    assert_eq!(encoding.mime_type, None);
    assert_eq!(encoding.content_type, None);
    assert_eq!(encoding.channels, None);
    assert_eq!(encoding.content_length, None);
    assert_eq!(set.content_type, None);
}

#[test]
fn a_description_too_long_to_mean_anything_is_not_copied_to_every_encoding() {
    let long = "x".repeat(5000);
    let set = set(
        &format!("mimeType='{long}' codecs='{long}'"),
        "<Representation/>",
    );
    assert_eq!(set.representations[0].mime_type, None);
    assert!(set.representations[0].codecs.is_empty());
}

#[test]
fn what_a_set_holds() {
    let kind = |attributes: &str, content: &str| set(attributes, content).content_type;
    let one = "<Representation mimeType='audio/mp4'/>";
    assert_eq!(kind("contentType='text'", one), Some(ContentType::Text));
    assert_eq!(kind("mimeType='video/mp4'", ""), Some(ContentType::Video));
    assert_eq!(kind("", one), Some(ContentType::Audio));
    assert_eq!(kind("mimeType='image/jpeg'", ""), Some(ContentType::Image));
    assert_eq!(
        kind("mimeType='application/mp4' codecs='wvtt'", ""),
        Some(ContentType::Text)
    );
    assert_eq!(
        kind("", "<ContentComponent contentType='audio'/>"),
        Some(ContentType::Audio)
    );
    // Pictures and sound in one stream: the MIME type decides.
    assert_eq!(
        kind(
            "mimeType='video/mp4'",
            "<ContentComponent contentType='audio'/><ContentComponent contentType='video'/>"
        ),
        Some(ContentType::Video)
    );
}

#[test]
fn channels_in_every_scheme() {
    let channels = |scheme: &str, value: &str| {
        let content = format!(
            "<Representation><AudioChannelConfiguration schemeIdUri='{scheme}' value='{value}'/>\
             </Representation>"
        );
        set("", &content).representations[0].channels
    };
    let count = "urn:mpeg:dash:23003:3:audio_channel_configuration:2011";
    let layout = "urn:mpeg:mpegB:cicp:ChannelConfiguration";
    let mask = "tag:dolby.com,2014:dash:audio_channel_configuration:2011";
    assert_eq!(channels(count, "2"), Some(2));
    assert_eq!(channels(count, "0"), None);
    assert_eq!(channels(layout, "6"), Some(6));
    assert_eq!(channels(layout, "7"), Some(8));
    assert_eq!(channels(layout, "99"), None);
    assert_eq!(channels(mask, "F801"), Some(6));
    assert_eq!(channels(mask, "0000"), None);
}

#[test]
fn roles_labels_and_key_frames() {
    let set = set(
        "",
        "<Role schemeIdUri='urn:mpeg:dash:role:2011' value='dub'/>\
         <Role schemeIdUri='urn:example:role' value='extra'/>\
         <Role schemeIdUri='urn:mpeg:dash:role:2011' value='commentary'/>\
         <Label/><Label lang='en'>Director &amp; crew</Label>",
    );
    assert_eq!(set.roles, ["dub", "commentary"]);
    assert_eq!(set.label.as_deref(), Some("Director & crew"));
    assert!(!set.trick_mode);

    for name in ["EssentialProperty", "SupplementalProperty"] {
        let scheme = "http://dashif.org/guidelines/trickmode";
        let content = format!("<{name} schemeIdUri='{scheme}' value='1'/>");
        assert!(self::set("", &content).trick_mode, "{name}");
    }
}

#[test]
fn sizes_and_dependencies() {
    let manifest = read(include_str!("manifests/single.mpd"));
    let sizes = manifest.periods[0]
        .adaptation_sets
        .iter()
        .map(|set| set.representations[0].content_length);
    assert_eq!(sizes.collect::<Vec<_>>(), [Some(1_740_123), Some(77_012)]);

    let layered = set("", "<Representation id='c' dependencyId='a  b'/>");
    assert_eq!(layered.representations[0].depends_on, ["a", "b"]);
}

#[test]
fn a_link_that_stands_for_nothing_leaves_its_element_out() {
    let nothing = "xlink:href='urn:mpeg:dash:resolve-to-zero:2013'";
    let manifest = read(&format!(
        "<MPD xmlns:xlink='http://www.w3.org/1999/xlink' mediaPresentationDuration='PT9S'>\
         <Period id='a' duration='PT4S'/><Period id='gone' duration='PT100S' {nothing}/>\
         <Period id='b'><AdaptationSet {nothing}/><AdaptationSet id='kept'/></Period></MPD>"
    ));
    assert_eq!(manifest.periods.len(), 2);
    assert_eq!(manifest.periods[1].start, seconds(4));
    assert_eq!(manifest.periods[1].duration, seconds(5));
    let sets = &manifest.periods[1].adaptation_sets;
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].id.as_deref(), Some("kept"));
}
