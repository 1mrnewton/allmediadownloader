//! The formats of an HLS master playlist.

use std::collections::{HashMap, HashSet};

use allmedia_hls::{MasterPlaylist, MediaType, Rendition, Variant};
use allmedia_types::{Format, FormatKind, Protocol};
use url::Url;

use super::{
    Candidate, Codecs, MAX_TEXT, clean_text, finish, fps, is_web, kbps, language, no_sound,
    short_side, sound, sound_ext,
};
use crate::util::new_format;

/// What is known about an `AUDIO` group from its renditions and from the
/// variants that name it.
#[derive(Default)]
struct Group {
    /// How many renditions have a playlist of their own.
    linked: usize,
    /// A rendition is inside the variants' own segments.
    inside: bool,
    /// A variant plays with it.
    used: bool,
    /// The first sound codec a variant names beside it.
    codec: Option<String>,
    /// The bitrate of the best of those variants.
    kbps: u32,
    /// The bitrates of the variants that play nothing but a track of this
    /// group.
    alone_kbps: Vec<Option<u32>>,
    /// The highest bitrate that is known of its tracks.
    sound_kbps: u32,
}

impl Group {
    /// The variants of this group have no sound of their own.
    ///
    /// A rendition without a link is in the variants' segments. A stream with
    /// its main language there and only the others apart is not silent.
    fn is_apart(&self) -> bool {
        self.linked > 0 && !self.inside
    }

    /// The bitrate of its track, where a variant states it: one without a
    /// picture, for a group with a single track. Several such variants must
    /// agree. If they don't, nothing says which of them is this track.
    fn stated_kbps(&self) -> Option<u32> {
        let (first, others) = self.alone_kbps.split_first()?;
        let agree = others.iter().all(|kbps| kbps == first);
        first.filter(|_| agree && self.linked == 1 && !self.inside)
    }
}

/// The formats of a master playlist: its variants, and the sound tracks that
/// have playlists of their own. Empty when the playlist announces a DRM key.
///
/// - A variant is [`FormatKind::VideoOnly`] when its sound is apart, and
///   [`FormatKind::AudioOnly`] when its `CODECS` name only sound and it has
///   no picture size. What the playlist gives as its bitrate, and with it the
///   id, counts the sound that goes with it, also when that is apart. From
///   `tbr_kbps` the sound that is apart is taken out, if its bitrate is known.
/// - A playlist that is listed several times, once with each group of sound
///   tracks, is one format.
/// - A sound track is in the list when a variant plays with it. It has a
///   bitrate only where one is stated: by a variant that is this sound alone,
///   by its name, its link or its group's id. Its `note` is its name and its
///   channels, and the bitrate where that is no measure: one that was only
///   read from words, beside a track that states none, or those of a dub that
///   has more bits than the main track.
///
/// See the [module](super) for ids, order and limits.
pub fn hls_formats(master: &MasterPlaylist) -> Vec<Format> {
    if master.protection().is_drm() {
        return Vec::new();
    }
    let mut groups = groups(master);
    let (mut sounds, at) = sounds(master, &groups);
    let mut others = Vec::with_capacity(master.variants.len());
    let mut seen = HashSet::new();
    for variant in master.variants.iter().filter(|v| is_web(&v.uri)) {
        let codecs = Codecs::of(&variant.codecs);
        if let Some(index) = at.get(&variant.uri)
            && is_sound(variant, &codecs)
        {
            // One sound track, listed both ways. The rendition has its name,
            // the variant its bitrate and its codec.
            let sound = &mut sounds[*index];
            if let Some(kbps) = bitrate(variant) {
                sound.format.tbr_kbps = Some(kbps);
                sound.is_read = false;
            }
            sound.format.acodec = codecs.audio.or(sound.format.acodec.take());
        } else if seen.insert(&variant.uri) {
            others.push(variant);
        }
    }
    // Before some of them are only in the notes.
    for rendition in audio(master) {
        let known = (rendition.uri.as_ref())
            .and_then(|uri| sounds[*at.get(uri)?].format.tbr_kbps)
            .zip(groups.get_mut(rendition.group_id.as_str()));
        if let Some((kbps, group)) = known {
            group.sound_kbps = group.sound_kbps.max(kbps);
        }
    }
    let others = others.into_iter().map(|v| from_variant(v, &groups));
    let mut candidates: Vec<Candidate> = others.collect();
    let has_nameless = candidates.iter().any(|c| !c.format.kind.has_video());
    sound::keep_the_main_track(&mut sounds, has_nameless);
    candidates.append(&mut sounds);
    finish(candidates)
}

fn groups(master: &MasterPlaylist) -> HashMap<&str, Group> {
    let mut groups: HashMap<&str, Group> = HashMap::new();
    for rendition in audio(master) {
        let group = groups.entry(&rendition.group_id).or_default();
        match rendition.uri {
            Some(_) => group.linked += 1,
            None => group.inside = true,
        }
    }
    for variant in &master.variants {
        let group = variant.audio.as_deref().and_then(|id| groups.get_mut(id));
        if let Some(group) = group {
            group.used = true;
            let kbps = bitrate(variant);
            group.kbps = group.kbps.max(kbps.unwrap_or(0));
            let codecs = Codecs::of(&variant.codecs);
            if is_sound(variant, &codecs) {
                group.alone_kbps.push(kbps);
            }
            if group.codec.is_none() {
                group.codec = codecs.audio;
            }
        }
    }
    groups
}

fn audio(master: &MasterPlaylist) -> impl Iterator<Item = &Rendition> {
    let renditions = master.renditions.iter();
    renditions.filter(|rendition| rendition.kind == MediaType::Audio)
}

/// The sound tracks with playlists of their own, each link once, and where in
/// the list each link is.
fn sounds<'a>(
    master: &'a MasterPlaylist,
    groups: &HashMap<&str, Group>,
) -> (Vec<Candidate>, HashMap<&'a Url, usize>) {
    let mut sounds = Vec::new();
    let mut at = HashMap::new();
    for rendition in audio(master) {
        let group = groups.get(rendition.group_id.as_str());
        let (Some(uri), Some(group)) = (&rendition.uri, group.filter(|g| g.used)) else {
            continue;
        };
        if !is_web(uri) || at.contains_key(uri) {
            continue;
        }
        at.insert(uri, sounds.len());
        let name = rendition.name.as_deref().and_then(clean_text);
        let stated = group.stated_kbps();
        let read = || sound::stated_kbps(name.as_deref(), uri, &rendition.group_id);
        sounds.push(Candidate {
            group: clean_text(&rendition.group_id),
            is_read: stated.is_none(),
            preference: match rendition {
                Rendition { default: true, .. } => 2,
                Rendition {
                    autoselect: true, ..
                } => 1,
                _ => 0,
            },
            weight: group.kbps,
            format: Format {
                kind: FormatKind::AudioOnly,
                protocol: Protocol::Hls,
                acodec: group.codec.clone(),
                language: language(rendition.language.as_deref()),
                note: sound::note(name.as_deref(), rendition.channel_count()),
                tbr_kbps: stated.or_else(read),
                ..new_format(
                    sound_id(rendition),
                    uri.clone(),
                    sound_ext(group.codec.as_deref()),
                )
            },
        });
    }
    (sounds, at)
}

fn from_variant(variant: &Variant, groups: &HashMap<&str, Group>) -> Candidate {
    let codecs = Codecs::of(&variant.codecs);
    let size = variant
        .resolution
        .filter(|size| size.width > 0 && size.height > 0);
    let group = variant.audio.as_deref().and_then(|id| groups.get(id));
    let kind = if is_sound(variant, &codecs) {
        FormatKind::AudioOnly
    } else if group.is_some_and(Group::is_apart)
        || (codecs.video.is_some() && codecs.audio.is_none())
    {
        FormatKind::VideoOnly
    } else {
        FormatKind::Muxed
    };
    let (width, height) = (size.map(|s| s.width), size.map(|s| s.height));
    let stated = bitrate(variant);
    let apart = group.filter(|_| kind == FormatKind::VideoOnly);
    let tbr_kbps = stated.map(|kbps| without_sound(kbps, apart));

    let mut id = "hls".to_owned();
    if let Some(side) = short_side(width, height) {
        id += &format!("-{side}p");
    }
    if let Some(kbps) = stated {
        id += &format!("-{kbps}");
    }
    let ext = if kind.has_video() {
        "mp4"
    } else {
        sound_ext(codecs.audio.as_deref())
    };
    Candidate {
        preference: 0,
        weight: tbr_kbps.unwrap_or(0),
        group: None,
        is_read: false,
        format: Format {
            kind,
            protocol: Protocol::Hls,
            vcodec: codecs.video,
            acodec: codecs.audio.filter(|_| kind.has_audio()),
            width,
            height,
            fps: fps(variant.frame_rate),
            tbr_kbps,
            note: no_sound(kind),
            ..new_format(id, variant.uri.clone(), ext)
        },
    }
}

/// Whether a variant holds nothing but sound.
fn is_sound(variant: &Variant, codecs: &Codecs) -> bool {
    let has_size = variant
        .resolution
        .is_some_and(|size| size.width > 0 && size.height > 0);
    codecs.audio.is_some() && codecs.video.is_none() && !has_size
}

/// The bitrate of a video whose sound is apart, in the group of these tracks.
///
/// Both numbers a playlist can give, `BANDWIDTH` and `AVERAGE-BANDWIDTH`, are
/// meant to be those of the video together with the tracks that play with it,
/// and of several tracks with the one that has most bits (RFC 8216, 4.3.4.2).
/// The sound is downloaded as a format of its own, with its own bitrate. So
/// the sizes of the two would count it twice if it stayed in here.
///
/// It stays when the playlist doesn't say how much of the number is sound, and
/// when what it says can't be: a track with more bits than the whole.
///
/// The result is an estimate and no more. Some packagers state the video
/// alone, ffmpeg 8.1.1 among them, and nothing in the playlist tells. Then
/// this is too low by the bitrate of the sound, and so is the size.
fn without_sound(kbps: u32, tracks: Option<&Group>) -> u32 {
    let sound = tracks.map_or(0, |group| group.sound_kbps);
    if sound < kbps { kbps - sound } else { kbps }
}

/// The average when it is given: a size worked out from the peak is too big.
fn bitrate(variant: &Variant) -> Option<u32> {
    kbps(variant.average_bandwidth).or_else(|| kbps(variant.bandwidth))
}

/// `hls-audio-` and the language, or the name of a track without one.
fn sound_id(rendition: &Rendition) -> String {
    let language = language(rendition.language.as_deref());
    let name = [language.as_deref(), rendition.name.as_deref()]
        .into_iter()
        .flatten()
        .map(slug)
        .find(|slug| !slug.is_empty());
    match name {
        Some(name) => format!("hls-audio-{name}"),
        None => "hls-audio".to_owned(),
    }
}

/// Lower case letters, digits and single dashes, for an id.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if out.len() == MAX_TEXT {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(out.trim_end_matches('-').len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(text: &str) -> Vec<Format> {
        let base = Url::parse("https://cdn.example/show/master.m3u8").expect("url");
        let playlist = allmedia_hls::parse(&format!("#EXTM3U\n{text}"), &base).expect("playlist");
        hls_formats(playlist.as_master().expect("master"))
    }

    fn variant(attributes: &str, link: &str) -> String {
        format!("#EXT-X-STREAM-INF:{attributes}\n{link}\n")
    }

    fn sound(attributes: &str) -> String {
        format!("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",{attributes}\n")
    }

    /// Id, kind and path of each format.
    fn brief(formats: &[Format]) -> Vec<(&str, FormatKind, &str)> {
        formats
            .iter()
            .map(|f| (f.id.as_str(), f.kind, f.url.path()))
            .collect()
    }

    fn notes(formats: &[Format]) -> Vec<&str> {
        formats.iter().filter_map(|f| f.note.as_deref()).collect()
    }

    #[test]
    fn kinds_of_variants() {
        use FormatKind::{AudioOnly, Muxed, VideoOnly};
        for (attributes, kind, ext) in [
            ("RESOLUTION=1280x720", Muxed, "mp4"),
            ("AUDIO=\"nobody\"", Muxed, "mp4"),
            ("CODECS=\"avc1.64001f,mp4a.40.2\"", Muxed, "mp4"),
            ("CODECS=\"avc1.64001f\"", VideoOnly, "mp4"),
            ("CODECS=\"mp4a.40.2\"", AudioOnly, "m4a"),
            // Something to look at after all: the codecs are incomplete.
            ("RESOLUTION=640x360,CODECS=\"mp4a.40.2\"", Muxed, "mp4"),
            ("CODECS=\"what.1\"", Muxed, "mp4"),
        ] {
            let got = &list(&variant(&format!("BANDWIDTH=900000,{attributes}"), "v"))[0];
            assert_eq!((got.kind, got.ext.as_str()), (kind, ext), "{attributes}");
            assert_eq!(got.acodec.is_some(), attributes.contains("mp4a"));
            let silent = (kind == VideoOnly).then_some("no sound");
            assert_eq!(got.note.as_deref(), silent, "{attributes}");
        }
    }

    #[test]
    fn sound_inside_the_segments_is_not_apart() {
        let video = variant("BANDWIDTH=900000,AUDIO=\"a\"", "v");
        let linked = sound("NAME=\"Two\",URI=\"two\"");
        let kinds = |text: &str| -> Vec<FormatKind> { list(text).iter().map(|f| f.kind).collect() };
        assert_eq!(
            kinds(&format!("{linked}{video}")),
            [FormatKind::VideoOnly, FormatKind::AudioOnly]
        );
        // The first language is in the video, the second has its own link.
        let inside = sound("NAME=\"One\",DEFAULT=YES");
        assert_eq!(
            kinds(&format!("{inside}{linked}{video}")),
            [FormatKind::Muxed, FormatKind::AudioOnly]
        );
        assert_eq!(kinds(&format!("{inside}{video}")), [FormatKind::Muxed]);
    }

    #[test]
    fn each_link_is_listed_once() {
        let text = [
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"lo\",LANGUAGE=\"en\",NAME=\"En\",URI=\"lo\"\n",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"hi\",LANGUAGE=\"en\",NAME=\"En\",URI=\"hi\"\n",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"spare\",LANGUAGE=\"en\",NAME=\"En\",URI=\"spare\"\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,AUDIO=\"lo\"\nv\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=990000,RESOLUTION=640x360,AUDIO=\"hi\"\nv\n",
            // The same quality on another server.
            "#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,AUDIO=\"lo\"\n//b.example/v\n",
        ]
        .concat();
        let formats = list(&text);
        assert_eq!(
            brief(&formats),
            [
                ("hls-360p-900-2", FormatKind::VideoOnly, "/v"),
                ("hls-360p-900", FormatKind::VideoOnly, "/show/v"),
                ("hls-audio-en", FormatKind::AudioOnly, "/show/lo"),
                ("hls-audio-en-2", FormatKind::AudioOnly, "/show/hi"),
            ]
        );
    }

    #[test]
    fn a_sound_track_listed_both_ways() {
        let text = [
            sound("NAME=\"English\",LANGUAGE=\"en\",URI=\"en\""),
            variant("BANDWIDTH=128000,CODECS=\"mp4a.40.5\",AUDIO=\"a\"", "en"),
            variant(
                "BANDWIDTH=900000,CODECS=\"avc1,mp4a.40.2\",AUDIO=\"a\"",
                "v",
            ),
        ]
        .concat();
        let formats = list(&text);
        assert_eq!(formats.len(), 2);
        let sound = &formats[1];
        assert_eq!(
            (sound.id.as_str(), sound.tbr_kbps),
            ("hls-audio-en", Some(128))
        );
        assert_eq!(sound.note.as_deref(), Some("English"));
        assert_eq!(sound.acodec.as_deref(), Some("mp4a.40.5"));
    }

    #[test]
    fn the_default_sound_comes_last() {
        let text = [
            sound("NAME=\"Main\",DEFAULT=YES,AUTOSELECT=YES,URI=\"main\""),
            sound("NAME=\"Dub\",AUTOSELECT=YES,URI=\"dub\""),
            sound("NAME=\"Talk\",URI=\"talk\""),
            variant("BANDWIDTH=1000000,AUDIO=\"a\"", "v"),
        ]
        .concat();
        let formats = list(&text);
        assert_eq!(notes(&formats), ["no sound", "Talk", "Dub", "Main"]);
    }

    #[test]
    fn the_bitrate_of_a_sound() {
        let rates = |text: &[String]| -> Vec<Option<u32>> {
            let formats = list(&text.concat());
            let sounds = formats
                .iter()
                .filter(|f| f.kind == FormatKind::AudioOnly && f.id.contains("audio"));
            sounds.map(|f| f.tbr_kbps).collect()
        };
        let video = variant(
            "BANDWIDTH=900000,CODECS=\"avc1,mp4a.40.2\",AUDIO=\"a\"",
            "v",
        );
        let alone = variant(
            "BANDWIDTH=130000,CODECS=\"mp4a.40.2\",AUDIO=\"a\"",
            "sound-only",
        );
        let one = sound("NAME=\"One\",URI=\"one\"");
        let two = sound("NAME=\"Two\",URI=\"two\"");
        // The rate of a video is not that of its sound.
        assert_eq!(rates(&[one.clone(), video.clone()]), [None]);
        // A variant of nothing but this sound states it.
        assert_eq!(
            rates(&[one.clone(), video.clone(), alone.clone()]),
            [Some(130)]
        );
        // Again on another server, and in another quality.
        let copy = alone.replace("sound-only", "//b.example/sound-only");
        let better = alone.replace("130000", "160000").replace("only", "hi");
        assert_eq!(
            rates(&[one.clone(), alone.clone(), copy.clone(), video.clone()]),
            [Some(130)]
        );
        for text in [
            [one.clone(), alone.clone(), better.clone(), video.clone()],
            [one.clone(), better, copy, alone.clone()],
        ] {
            assert_eq!(rates(&text), [None]);
        }
        // Of which of two tracks, it does not say.
        assert_eq!(rates(&[one, two, video, alone]), [None, None]);
    }

    /// The size worked out for a video, and that for the sound beside it, add
    /// up to what the playlist says of both.
    #[test]
    fn the_bitrate_of_a_video_is_without_the_sound_that_is_apart() {
        let video = |attributes: &str| {
            variant(
                &format!("{attributes},RESOLUTION=640x360,CODECS=\"avc1,mp4a.40.2\",AUDIO=\"a\""),
                "v",
            )
        };
        let one = sound("NAME=\"One\",DEFAULT=YES,URI=\"audio_128k\"");
        let better = sound("NAME=\"Surround\",URI=\"audio_384k\"");
        let silent = sound("NAME=\"One\",URI=\"one\"");
        let alone = variant("BANDWIDTH=96000,CODECS=\"mp4a.40.2\",AUDIO=\"a\"", "one");
        let peak = "BANDWIDTH=1000000";
        let both = "BANDWIDTH=1000000,AVERAGE-BANDWIDTH=700000";
        for (text, id, want) in [
            ([one.clone(), video(peak)].concat(), 1000, 872),
            ([one.clone(), video(both)].concat(), 700, 572),
            // The number is that of the greatest combination.
            (
                [one.clone(), better.clone(), video(both)].concat(),
                700,
                316,
            ),
            // Stated further down, by a variant of its own.
            (
                [silent.clone(), video(both), alone.clone()].concat(),
                700,
                604,
            ),
            // How much of it is sound is not known, or can't be true.
            ([silent.clone(), video(both)].concat(), 700, 700),
            ([better, video("BANDWIDTH=300000")].concat(), 300, 300),
        ] {
            let formats = list(&text);
            let first = &formats[0];
            assert_eq!(first.kind, FormatKind::VideoOnly);
            // The id is a name, and stays the playlist's.
            assert_eq!(first.id, format!("hls-360p-{id}"), "{text}");
            assert_eq!(first.tbr_kbps, Some(want), "{text}");
        }

        // Here the sound of the first language is part of the video.
        let inside = sound("NAME=\"Zero\",DEFAULT=YES");
        let formats = list(&[inside, one, video(peak)].concat());
        assert_eq!(
            (formats[0].kind, formats[0].tbr_kbps),
            (FormatKind::Muxed, Some(1000))
        );
    }

    #[test]
    fn a_dub_does_not_win_by_its_bitrate() {
        let text = [
            sound("NAME=\"Main\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"main\""),
            sound("NAME=\"Dub\",LANGUAGE=\"es\",URI=\"audio_128k\""),
            sound("NAME=\"Comment\",LANGUAGE=\"en\",URI=\"audio_64k\""),
            variant("BANDWIDTH=1000000,AUDIO=\"a\"", "v"),
        ]
        .concat();
        let formats = list(&text);
        assert_eq!(
            notes(&formats),
            ["no sound", "Comment, 64 kbit/s", "Dub, 128 kbit/s", "Main"]
        );
        assert!(formats[1..].iter().all(|f| f.tbr_kbps.is_none()));

        // Nothing to fear when the main track states a higher one.
        let text = text.replace("\"main\"", "\"audio_192k\"");
        let rates: Vec<_> = list(&text)[1..].iter().map(|f| f.tbr_kbps).collect();
        assert_eq!(rates, [Some(64), Some(128), Some(192)]);
    }

    /// Nor when the playlist lists each of them as a variant of its own.
    #[test]
    fn a_dub_does_not_win_by_the_bitrate_of_a_variant() {
        let alone = |kbps: u32, link: &str| {
            let attributes = format!("BANDWIDTH={kbps}000,CODECS=\"mp4a.40.2\",AUDIO=\"a\"");
            variant(&attributes, link)
        };
        let text = [
            sound("NAME=\"Main\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"main\""),
            sound("NAME=\"Dub\",LANGUAGE=\"es\",URI=\"dub\""),
            sound("NAME=\"Comment\",LANGUAGE=\"en\",URI=\"comment\""),
            variant("BANDWIDTH=1000000,RESOLUTION=640x360,AUDIO=\"a\"", "v"),
            alone(128, "main"),
            alone(192, "dub"),
            alone(160, "comment"),
        ]
        .concat();
        let formats = list(&text);
        assert_eq!(
            notes(&formats),
            ["no sound", "Comment, 160 kbit/s", "Dub, 192 kbit/s", "Main"]
        );
        let rates: Vec<_> = formats[1..].iter().map(|f| f.tbr_kbps).collect();
        assert_eq!(rates, [None, None, Some(128)]);
    }

    /// The tracks of a dub are compared among themselves, for whoever asks for
    /// its language.
    #[test]
    fn a_dub_whose_tracks_state_only_one_bitrate() {
        let group = |id: &str, text: String| text.replace("\"a\"", &format!("\"{id}\""));
        let two = |lo: &str, hi: &str| {
            let tracks = |main: &str, dub: &str| {
                sound(&format!("NAME=\"Main\",LANGUAGE=\"en\",DEFAULT=YES,{main}"))
                    + &sound(&format!("NAME=\"Dub\",LANGUAGE=\"es\",{dub}"))
            };
            [
                group("lo", tracks("URI=\"audio_64k\"", lo)),
                group("hi", tracks("URI=\"audio_128k\"", hi)),
                group("lo", variant("BANDWIDTH=900000,AUDIO=\"a\"", "v")),
                group("hi", variant("BANDWIDTH=2000000,AUDIO=\"a\"", "w")),
            ]
            .concat()
        };
        let formats = list(&two("URI=\"es_audio_32k\"", "URI=\"es\""));
        let shown = formats[2..].iter().map(|f| (f.url.path(), f.tbr_kbps));
        assert_eq!(
            shown.collect::<Vec<_>>(),
            [
                ("/show/es_audio_32k", None),
                ("/show/es", None),
                ("/show/audio_64k", Some(64)),
                ("/show/audio_128k", Some(128)),
            ]
        );
        assert_eq!(notes(&formats[2..4]), ["Dub, 32 kbit/s", "Dub"]);
    }

    #[test]
    fn ids_of_sound_tracks() {
        for (attributes, want) in [
            ("LANGUAGE=\"pt-BR\",NAME=\"x\"", "hls-audio-pt-br"),
            ("LANGUAGE=\"und\",NAME=\"Main (5.1)\"", "hls-audio-main-5-1"),
            ("LANGUAGE=\"日\",NAME=\"--\"", "hls-audio"),
            ("CHANNELS=\"2\"", "hls-audio"),
        ] {
            let text = sound(&format!("{attributes},URI=\"s\"")) + &variant("AUDIO=\"a\"", "v");
            assert_eq!(list(&text)[1].id, want, "{attributes}");
        }
        assert_eq!(slug(&"a ".repeat(100)).len(), MAX_TEXT - 1);
    }

    #[test]
    fn what_a_variant_does_not_say() {
        let ids = |attributes: &str| list(&variant(attributes, "v"))[0].id.clone();
        assert_eq!(ids("PROGRAM-ID=1"), "hls");
        assert_eq!(ids("RESOLUTION=1080x1920"), "hls-1080p");
        assert_eq!(ids("BANDWIDTH=64000"), "hls-64");
        assert_eq!(ids("BANDWIDTH=9,RESOLUTION=0x0"), "hls");
        assert_eq!(
            ids("BANDWIDTH=9000000,AVERAGE-BANDWIDTH=5000000"),
            "hls-5000"
        );
    }

    #[test]
    fn links_that_are_not_for_the_web() {
        let text = [
            sound("NAME=\"x\",URI=\"file:///etc/passwd\""),
            variant("BANDWIDTH=1000000,AUDIO=\"a\"", "file:///etc/hosts"),
            variant("BANDWIDTH=2000000,AUDIO=\"a\"", "v"),
        ]
        .concat();
        assert_eq!(
            brief(&list(&text)),
            [("hls-2000", FormatKind::VideoOnly, "/show/v")]
        );
    }
}
