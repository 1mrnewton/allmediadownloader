//! What a manifest says about its sound tracks beyond their names: how many
//! channels one has, its bitrate, and what tells two of them apart.
//!
//! Nothing here is a guess. A number counts as a bitrate only when what is
//! written around it says so, and a track of which nothing is stated keeps
//! its fields empty.

use std::collections::{HashMap, HashSet};

use allmedia_types::{Format, FormatKind};
use url::Url;

use super::{Candidate, codec_kind, joined_note};

/// The bitrates a sound track can have, in kbit/s. A smaller number with a
/// `k` is a picture's width (`4k`) and a larger one the bitrate of a video.
const RATES: std::ops::RangeInclusive<u32> = 16..=1536;

/// The sampling rates of sound, in Hz. A bare number like these in a link may
/// be one, and so may a bitrate in bit/s.
const SAMPLING_RATES: [u32; 8] = [
    16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 88_200, 96_000,
];

/// The bitrates that sound is usually made with, in kbit/s.
const USUAL_KBPS: [u32; 17] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 192, 224, 256, 320, 384, 448,
];

/// How a packager names the playlists of its sound tracks: `HLS_AUDIO_128`,
/// with the kbit/s. The DASH manifest beside them states the same rates.
const NAMED_BY_RATE: &str = "HLS_AUDIO_";

/// The note of a sound track: its name and its channels, unless the name says
/// those already.
pub(super) fn note(name: Option<&str>, channels: Option<u32>) -> Option<String> {
    let channels = channels.and_then(layout);
    let is_said = |channels: &String| {
        let name = name.unwrap_or_default().to_lowercase();
        name.contains(channels.as_str())
    };
    let channels = channels.filter(|channels| !is_said(channels));
    joined_note([name, channels.as_deref()])
}

/// The usual words for a number of channels.
fn layout(channels: u32) -> Option<String> {
    Some(match channels {
        0 => return None,
        1 => "mono".into(),
        2 => "stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} channels"),
    })
}

/// What a codec is called, for telling two tracks apart.
pub(super) fn codec_name(codec: &str) -> String {
    let codec = codec.to_ascii_lowercase();
    match codec.as_str() {
        "mp4a.40.5" | "mp4a.40.29" => "HE-AAC",
        "mp4a.40.34" | "mp4a.69" | "mp4a.6b" | "mp3" => "MP3",
        "ac-3" => "AC-3",
        "ec-3" => "E-AC-3",
        "opus" => "Opus",
        "flac" => "FLAC",
        "alac" => "ALAC",
        other if other == "mp4a" || other.starts_with("mp4a.40") => "AAC",
        other => other,
    }
    .to_owned()
}

/// The bitrate of a track where its name, its link or the id of its group
/// states it. In a link that is the number after a codec (`/mp4a/128000/`),
/// or one with its unit in a name that says it is sound (`audio_128k.m3u8`).
///
/// After a codec there may be something else as well: the id of the sound
/// (`/mp3/123456/`), which is hardly ever a whole number of kbit/s, or its
/// sampling rate (`/aac/48000/`). Such a number counts only if the group is
/// named by it too: groups are there for the qualities, and all of those mostly
/// have one sampling rate.
pub(super) fn stated_kbps(name: Option<&str>, url: &Url, group: &str) -> Option<u32> {
    let in_group = || says_sound(group).then(|| with_unit(group)).flatten();
    name.and_then(in_name)
        .or_else(|| in_link(url, group))
        .or_else(in_group)
}

fn in_link(url: &Url, group: &str) -> Option<u32> {
    let parts: Vec<&str> = url.path_segments()?.collect();
    let after_codec = parts.windows(2).find_map(|pair| {
        let bits: u32 = match codec_kind(pair[0]) {
            Some(FormatKind::AudioOnly) if !is_lossless(pair[0]) => pair[1].parse().ok()?,
            _ => return None,
        };
        let names_group = || words(group).iter().any(|(_, word)| *word == pair[1]);
        let is_usual = bits.is_multiple_of(1000) && !SAMPLING_RATES.contains(&bits);
        let is_bitrate = is_usual || names_group();
        Some(bits / 1000).filter(|kbps| is_bitrate && RATES.contains(kbps))
    });
    let last = parts.last()?;
    after_codec.or_else(|| named_by_rate(last)).or_else(|| {
        let mut named = parts.iter().rev().filter(|part| says_sound(part));
        named.find_map(|part| with_unit(part))
    })
}

/// Whether a codec has no bitrate to choose: a number beside it is something
/// else.
fn is_lossless(codec: &str) -> bool {
    ["flac", "alac"]
        .iter()
        .any(|one| codec.eq_ignore_ascii_case(one))
}

/// `HLS_AUDIO_128.m3u8`, `HLS_AUDIO_160_K_v4.m3u8`.
fn named_by_rate(file: &str) -> Option<u32> {
    let rest = file.strip_prefix(NAMED_BY_RATE)?;
    let digits = rest.split(['.', '_']).next()?;
    digits.parse().ok().filter(|kbps| RATES.contains(kbps))
}

/// Whether one of the words in a name says that it is of sound.
fn says_sound(text: &str) -> bool {
    let is_sound = |(_, word): &(usize, &str)| {
        ["audio", "aac", "sound"]
            .iter()
            .any(|one| word.eq_ignore_ascii_case(one))
    };
    words(text).iter().any(is_sound)
}

/// The bitrate in the name of a track. A name is made of words, and there a
/// `k` alone can count anything: `Radio 100k FM`, `Top 100K`. So it takes the
/// whole unit, or at the end of the name a number that sound is usually made
/// with: `English 128k`.
fn in_name(name: &str) -> Option<u32> {
    let kbps = with_unit(name)?;
    let lower = name.to_ascii_lowercase();
    let has_unit = ["kbps", "kbit", "kb/s"]
        .iter()
        .any(|unit| lower.contains(unit));
    let is_last = || {
        let number = words(name).into_iter().rev().nth(1);
        number.is_some_and(|(_, word)| word.parse() == Ok(kbps))
    };
    (has_unit || USUAL_KBPS.contains(&kbps) && is_last()).then_some(kbps)
}

/// The number of a text that has kbit/s for its unit: `128k`, `128 kbps`,
/// `160_K`. `None` if there are several and they differ: one of them is
/// something else.
fn with_unit(text: &str) -> Option<u32> {
    let words = words(text);
    let mut found = None;
    for (at, pair) in words.windows(2).enumerate() {
        let [(number_at, number), (unit_at, unit)] = *pair else {
            continue;
        };
        let Ok(kbps) = number.parse::<u32>() else {
            continue;
        };
        let is_unit = match unit.to_ascii_lowercase().as_str() {
            // These are also sampling rates: 44.1 and 48 kHz.
            "k" => !matches!(kbps, 44 | 48),
            "kb" | "kbit" | "kbits" | "kbps" => true,
            _ => false,
        };
        let is_beside = unit_at - (number_at + number.len()) <= 1;
        let next = words.get(at + 2);
        let is_whole = next.is_none_or(|(next_at, _)| *next_at > unit_at + unit.len());
        if !(is_unit && is_beside && is_whole && RATES.contains(&kbps)) {
            continue;
        }
        if found.is_some_and(|other| other != kbps) {
            return None;
        }
        found = Some(kbps);
    }
    found
}

/// The runs of letters and the runs of digits in a text, and where each is.
fn words(text: &str) -> Vec<(usize, &str)> {
    let class = |byte: u8| match byte {
        b'0'..=b'9' => 1,
        b'a'..=b'z' | b'A'..=b'Z' => 2,
        _ => 0,
    };
    let mut words = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    for end in 1..=bytes.len() {
        let kind = class(bytes[start]);
        if end < bytes.len() && class(bytes[end]) == kind {
            continue;
        }
        if kind != 0 {
            words.push((start, &text[start..end]));
        }
        start = end;
    }
    words
}

/// Keeps a track from being taken for its bitrate alone. The selector prefers
/// the track with more bits and counts one that states none as nothing, and
/// here only some tracks may state theirs. So a rate that was read from words
/// moves into the note where it would win over
///
/// - the main track, for a dub or a comment;
/// - a track like it, of the same language and as much recommended, that says
///   nothing: that one may well be the better of the two.
///
/// A rate that the playlist itself states, by a variant that is this track
/// alone, stays for the main track of each group: only that of a dub or a
/// comment moves, however much they are recommended. Some packagers make every
/// track the default. A track that states nothing loses against a rate that
/// stays whatever the others say, and then keeps none of them from stating
/// theirs. The same goes for a variant that is sound and no track of the list
/// (`has_nameless`), which states its rate too.
///
/// All of this holds among the tracks of each language as well, which can be
/// asked for.
pub(super) fn keep_the_main_track(sounds: &mut [Candidate], has_nameless: bool) {
    let mut languages: HashMap<_, Vec<usize>> = HashMap::new();
    for (at, sound) in sounds.iter().enumerate() {
        let language = sound.format.language.clone();
        languages.entry(language).or_default().push(at);
    }
    for alike in languages.values() {
        keep_the_main_of(sounds, alike, has_nameless);
    }
    let all: Vec<usize> = (0..sounds.len()).collect();
    keep_the_main_of(sounds, &all, has_nameless);
}

/// [`keep_the_main_track`] among the tracks at these places.
fn keep_the_main_of(sounds: &mut [Candidate], places: &[usize], has_nameless: bool) {
    let these = || places.iter().map(|at| &sounds[*at]);
    // Of equals the first, as in the finished list.
    let Some(main) = these().rev().max_by_key(|sound| sound.rank()) else {
        return;
    };
    let is_like_main = |sound: &&Candidate| {
        sound.preference == main.preference && sound.format.language == main.format.language
    };
    let is_dub = |sound: &Candidate| {
        let languages = (&sound.format.language, &main.format.language);
        matches!(languages, (Some(its), Some(main)) if its != main)
    };
    // The tracks of a group are different things, and not one thing in several
    // qualities: those are in groups of their own. So each group has one main
    // track, and what is beside it is a dub or a comment, also where nothing
    // but the order says which is which.
    let mut mains: HashMap<_, &Candidate> = HashMap::new();
    for sound in these().filter(|sound| !is_dub(sound)) {
        let first = mains.entry(&sound.group).or_insert(sound);
        if sound.preference > first.preference {
            *first = sound;
        }
    }
    let is_a_main = |sound: &Candidate| {
        let of_group = mains.get(&sound.group);
        of_group.is_some_and(|main| std::ptr::eq(*main, sound))
    };
    let stays = |sound: &Candidate| !sound.is_read && is_a_main(sound);
    let is_stated = |sound: &Candidate| sound.format.tbr_kbps.is_some() && stays(sound);
    let is_measured = has_nameless || these().any(is_stated);
    let mut rates = these().filter(is_like_main).map(|s| s.format.tbr_kbps);
    let highest = rates
        .try_fold(0, |most, rate| Some(most.max(rate?)))
        // One of them doesn't say. Then there is nothing to compare with, or
        // only the main tracks of the groups that do: a comment that is as
        // much recommended must not be the measure of itself.
        .or_else(|| {
            let mains = these().filter(|s| is_measured && is_like_main(s) && is_a_main(s));
            mains.filter_map(|sound| sound.format.tbr_kbps).max()
        });
    let loses = |sound: &Candidate| sound.format.tbr_kbps > highest && !stays(sound);
    // A dub keeps all of its rates or none. Without that of its best track the
    // others would win where its language is asked for.
    let mut dubs: HashSet<_> = these()
        .filter(|sound| loses(sound) && sound.format.language != main.format.language)
        .map(|sound| &sound.format.language)
        .collect();
    dubs.remove(&None);
    let moved: Vec<usize> = places
        .iter()
        .filter(|at| loses(&sounds[**at]) || dubs.contains(&sounds[**at].format.language))
        .copied()
        .collect();
    for at in moved {
        let format = &mut sounds[at].format;
        let Some(kbps) = format.tbr_kbps.take() else {
            continue;
        };
        let is_said = format.note.as_deref().and_then(with_unit) == Some(kbps);
        let rate = (!is_said).then(|| format!("{kbps} kbit/s"));
        format.note = joined_note([format.note.as_deref(), rate.as_deref()]);
    }
}

/// Lets the notes of sound tracks that look the same say what tells them
/// apart: their codecs, or else the ids of their groups.
pub(super) fn tell_apart(candidates: &mut [Candidate]) {
    let codec = |sound: &Candidate| sound.format.acodec.as_deref().map(codec_name);
    let group = |sound: &Candidate| sound.group.clone();
    name_equals(candidates, codec);
    name_equals(candidates, group);
}

/// Adds `what` to the notes of those tracks that look the same, where it is
/// not the same for all of them.
fn name_equals(candidates: &mut [Candidate], what: impl Fn(&Candidate) -> Option<String>) {
    let looks = |format: &Format| {
        (
            format.note.clone(),
            format.language.clone(),
            format.tbr_kbps,
        )
    };
    let mut alike: HashMap<_, Vec<usize>> = HashMap::new();
    for (at, candidate) in candidates.iter().enumerate() {
        if candidate.format.kind == FormatKind::AudioOnly {
            alike.entry(looks(&candidate.format)).or_default().push(at);
        }
    }
    for same in alike.into_values() {
        let words: Vec<_> = same.iter().map(|at| what(&candidates[*at])).collect();
        if words.iter().all(|word| *word == words[0]) {
            continue;
        }
        for (at, word) in same.into_iter().zip(words) {
            let note = &mut candidates[at].format.note;
            *note = joined_note([note.as_deref(), word.as_deref()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_in_words() {
        for (name, channels, want) in [
            (Some("English"), Some(2), Some("English, stereo")),
            (Some("English"), Some(6), Some("English, 5.1")),
            (Some("English (5.1)"), Some(6), Some("English (5.1)")),
            (Some("Stereo"), Some(2), Some("Stereo")),
            (Some("English"), Some(16), Some("English, 16 channels")),
            (Some("English"), None, Some("English")),
            (Some("English"), Some(0), Some("English")),
            (None, Some(1), Some("mono")),
            (None, Some(8), Some("7.1")),
            (None, None, None),
        ] {
            assert_eq!(note(name, channels).as_deref(), want, "{name:?}");
        }
    }

    #[test]
    fn numbers_with_a_unit() {
        for (text, want) in [
            ("English 128k", Some(128)),
            ("English (128 kbps)", Some(128)),
            ("320 kbit/s", Some(320)),
            ("192 kb/s", Some(192)),
            ("audio_160_K_v4", Some(160)),
            ("audio-96k-96kbps", Some(96)),
            // Nothing says what these are.
            ("128", None),
            ("audio 0", None),
            ("audio_2", None),
            ("English 2 k", None),
            // A picture, a video's rate, sampling rates.
            ("4k", None),
            ("5000k", None),
            ("48k", None),
            ("44.1 kHz", None),
            ("48 kHz", None),
            ("48 kbps", Some(48)),
            // One of the two is something else.
            ("aac_96k_128k", None),
            // Letters of a code.
            ("f128k9", None),
            ("128  k", None),
            ("é128ké", Some(128)),
            ("", None),
            ("99999999999k", None),
        ] {
            assert_eq!(with_unit(text), want, "{text}");
        }
    }

    /// What sites and packagers write, and numbers that look like it.
    #[test]
    fn numbers_that_are_a_bitrate_and_numbers_that_are_not() {
        for (name, link, group, want) in [
            // X, Reddit in two generations, Apple.
            (
                "Audio",
                "/pu/pl/mp4a/128000/t.m3u8",
                "audio-128000",
                Some(128),
            ),
            ("Audio", "/pu/pl/mp4a/64000/t.m3u8", "audio-64000", Some(64)),
            ("Audio", "/pu/pl/mp4a/32000/t.m3u8", "audio-32000", Some(32)),
            ("Default", "/v/HLS_AUDIO_160_K_v4.m3u8", "0", Some(160)),
            ("Default", "/v/HLS_AUDIO_64.m3u8", "audio-1", Some(64)),
            ("English", "/adv/a1/prog_index.m3u8", "a1", None),
            // An id after a codec.
            ("a", "/audio/mp3/123456/playlist.m3u8", "a", None),
            ("a", "/music/aac/918273/index.m3u8", "a", None),
            ("a", "/audio/mp3/1048576/p.m3u8", "a", None),
            // The group knows better.
            ("a", "/audio/aac/125588/p.m3u8", "aac-125588", Some(125)),
            // Names of stations and shows.
            ("Radio 100k FM", "/a.m3u8", "a", None),
            ("Top 100K, live", "/a.m3u8", "a", None),
            ("Top 100K", "/a.m3u8", "a", None),
            ("128k Radio", "/a.m3u8", "a", None),
            ("English 48k", "/a.m3u8", "a", None),
            ("English 128k", "/a.m3u8", "a", Some(128)),
            ("English (320K)", "/a.m3u8", "a", Some(320)),
            ("128 kbps English", "/a.m3u8", "a", Some(128)),
            ("English 100 kbit/s, live", "/a.m3u8", "a", Some(100)),
            ("English, 192 kb/s", "/a.m3u8", "a", Some(192)),
            // Another word may still say it.
            ("Radio 100k FM", "/audio_96k.m3u8", "a", Some(96)),
        ] {
            let url = Url::parse(&format!("https://cdn.example{link}")).expect("url");
            let got = stated_kbps(Some(name), &url, group);
            assert_eq!(got, want, "{name}, {link}, {group}");
        }
    }

    #[test]
    fn bitrates_in_links() {
        for (path, want) in [
            ("/pl/mp4a/128000/token.m3u8", Some(128)),
            ("/pl/aac/64000/token.m3u8", Some(64)),
            ("/pl/mp4a/192000/token.m3u8", Some(192)),
            // Sampling rates, as far as anybody can tell.
            ("/pl/mp4a/32000/token.m3u8", None),
            ("/pl/aac/44100/token.m3u8", None),
            ("/pl/aac/48000/token.m3u8", None),
            ("/pl/opus/48000/token.m3u8", None),
            ("/pl/opus/16000/token.m3u8", None),
            ("/pl/mp3/22050/token.m3u8", None),
            ("/pl/flac/96000/token.m3u8", None),
            ("/pl/flac/192000/token.m3u8", None),
            // The part of a video: its start and its end.
            ("/pl/mp4a/0/3000/128000/token.m4s", None),
            ("/pl/avc1/128000/token.m3u8", None),
            ("/pl/mp4a/12/token.m3u8", None),
            ("/v/HLS_AUDIO_64.m3u8", Some(64)),
            ("/v/HLS_AUDIO_160_K_v4.m3u8", Some(160)),
            ("/v/HLS_AUDIO_2.m3u8", None),
            ("/v/HLS_AUDIO.m3u8", None),
            ("/v/HLS_128.m3u8", None),
            ("/v/audio_128k.m3u8", Some(128)),
            ("/v/audio_128k/index.m3u8", Some(128)),
            ("/v/aac-lc-96k/index.m3u8", Some(96)),
            // Nothing says that this number is the sound's.
            ("/v/audio_128.m3u8", None),
            ("/show_800k/audio/index.m3u8", None),
            ("/show_800k/en.m3u8", None),
            ("/", None),
        ] {
            let url = Url::parse(&format!("https://cdn.example{path}")).expect("url");
            assert_eq!(stated_kbps(None, &url, "a"), want, "{path}");
        }
    }

    #[test]
    fn bitrates_in_the_ids_of_groups() {
        let url = Url::parse("https://cdn.example/a.m3u8").expect("url");
        assert_eq!(stated_kbps(None, &url, "audio-64k"), Some(64));
        assert_eq!(stated_kbps(None, &url, "audio-64"), None);
        // It says what the number in the link is.
        let link = Url::parse("https://cdn.example/pl/mp4a/32000/a.m3u8").expect("url");
        assert_eq!(stated_kbps(None, &link, "audio-32000"), Some(32));
        assert_eq!(stated_kbps(None, &link, "audio-132000"), None);
        assert_eq!(stated_kbps(None, &link, "audio-0"), None);
        // A group for videos of this rate.
        assert_eq!(stated_kbps(None, &url, "800k"), None);
        // The name speaks of the track itself.
        assert_eq!(stated_kbps(Some("96 kbps"), &url, "audio-64k"), Some(96));
    }

    #[test]
    fn names_of_codecs() {
        for (codec, want) in [
            ("mp4a.40.2", "AAC"),
            ("mp4a", "AAC"),
            ("mp4a.40.5", "HE-AAC"),
            ("mp4a.40.34", "MP3"),
            ("ec-3", "E-AC-3"),
            ("Opus", "Opus"),
            ("fLaC", "FLAC"),
            ("mhm1.0x0d", "mhm1.0x0d"),
        ] {
            assert_eq!(codec_name(codec), want);
        }
    }
}
