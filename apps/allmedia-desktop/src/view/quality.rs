//! Between the format sheet and the core: what the core found becomes what
//! the sheet offers, the choice becomes the core's, and a refusal becomes
//! what the sheet does next. Plain data, no drawing.
//!
//! The core alone decides what can be downloaded. It says beforehand what
//! the best quality takes; about any other choice it speaks when it gets it.
//! So a preset says what it gives only where that is sure, and else nothing.

use allmedia_core::{
    Choice as CoreChoice, CoreError, DEFAULT_FORMAT, FailureKind, Format, FormatKind, FormatPick,
    Inspection, MediaInfo, Preset as CorePreset, Protocol, Quality, Selection, Selector,
};

use super::words;
use crate::{
    sheet::{Answers, Choice, Contents, Offer, Preset, Reason, Take},
    theme::FileKind,
};

/// The presets, in the order of their rows. The height is the one that the
/// user has set as the default, if that is a height.
fn presets(default: &Quality) -> [Preset; 4] {
    let height = match preset(default) {
        up_to @ Preset::UpTo(_) => up_to,
        _ => Preset::UpTo(720),
    };
    [Preset::Best, height, Preset::Compatible, Preset::Audio]
}

/// The preset that a sheet begins with where this is the default.
pub(super) fn preset(default: &Quality) -> Preset {
    match default {
        // One in the core's own language has no row.
        Quality::Best | Quality::Selector(_) => Preset::Best,
        Quality::UpTo(lines) => Preset::UpTo(*lines),
        Quality::Compatible => Preset::Compatible,
        Quality::Audio => Preset::Audio,
    }
}

/// The default that this preset becomes.
pub(super) fn default(preset: Preset) -> Quality {
    match preset {
        Preset::Best => Quality::Best,
        Preset::UpTo(lines) => Quality::UpTo(lines),
        Preset::Compatible => Quality::Compatible,
        Preset::Audio => Quality::Audio,
    }
}

/// What becomes of a download that waits for an answer.
#[derive(Debug)]
pub(super) enum Found {
    /// It is one video or sound, and a sheet asks for its quality.
    Sheet(Box<Offer>),
    /// There is nothing to ask, and this is the answer.
    Take(CoreChoice),
}

/// What to do about what the core found. An error is why there is nothing to
/// be done: no sheet opens for something that can't be downloaded at all.
pub(super) fn found(
    found: Result<Inspection, CoreError>,
    default: &Quality,
) -> Result<Found, CoreError> {
    Ok(match found? {
        Inspection::Media {
            info,
            pick: Err(why),
            ..
        } if is_out_of_reach(&info, why.kind) => return Err(CoreError::Failed(why)),
        // There is no sheet for several videos yet. So every one of them is
        // taken, as where there is no window.
        Inspection::Playlist(list) => Found::Take(CoreChoice::Items {
            items: (0..list.entries.len()).collect(),
            selector: None,
        }),
        // A file is what it is. It only gets here if the link led to
        // something else before.
        found => match offer(&found, default) {
            Some(offer) => Found::Sheet(Box::new(offer)),
            None => Found::Take(CoreChoice::Selector(DEFAULT_FORMAT.to_owned())),
        },
    })
}

/// Whether nothing at all can be had where the core could not pick by itself,
/// for this reason. When that is not certain a sheet opens: a choice too many
/// is refused in it, but a video that is said to have failed can't be chosen.
fn is_out_of_reach(info: &MediaInfo, why: FailureKind) -> bool {
    if info.drm {
        return true;
    }
    let left = || {
        info.formats
            .iter()
            .filter(|format| !is_whole_manifest(format))
    };
    if left().any(|format| format.protocol == Protocol::Http) {
        // A file can be had, whatever became of the streams beside it.
        return false;
    }
    if info.is_live {
        return true;
    }
    if is_for_now(why) {
        // The core went no further than the first stream whose server did not
        // answer. It has not asked for the others. The tracks of a manifest
        // are one stream: they share its link.
        return are_all_one(left().map(|format| &format.url));
    }
    // It has tried every stream that is whole, and every one there is where all
    // are pictures or all are sounds. A picture and a sound can still be taken
    // without each other.
    left().all(|format| format.kind == FormatKind::Muxed)
        || are_all_one(info.formats.iter().map(|format| format.kind))
}

/// Whether it can be otherwise in a minute.
fn is_for_now(why: FailureKind) -> bool {
    matches!(
        why,
        FailureKind::Network | FailureKind::Server | FailureKind::RateLimited
    )
}

/// Whether these are the same, however many there are.
fn are_all_one<T: PartialEq>(mut items: impl Iterator<Item = T>) -> bool {
    let first = items.next();
    items.all(|item| Some(item) == first)
}

/// A DASH manifest that nobody has taken apart into its tracks. The core
/// can't take it: nobody knows what is in it.
fn is_whole_manifest(format: &Format) -> bool {
    format.protocol == Protocol::Dash && format.track.is_none()
}

/// What there is on the page.
pub(super) fn media(offer: &Offer) -> FileKind {
    let has_picture = match &offer.contents {
        Contents::One { formats, .. } => formats.iter().any(|format| format.kind.has_video()),
        Contents::Several(_) => true,
    };
    if has_picture {
        FileKind::Video
    } else {
        FileKind::Audio
    }
}

/// What the sheet offers for one video or sound. `None` for a file.
fn offer(found: &Inspection, default: &Quality) -> Option<Offer> {
    let Inspection::Media { info, pick, .. } = found else {
        return None;
    };
    let answers = Answers {
        presets: &presets(default),
        takes: &|info, preset| match (preset, pick) {
            (Preset::Best, Ok(pick)) => Picked::of(pick).take(),
            (Preset::Best, Err(why)) => Take::Nothing(reason(why.kind)),
            (_, pick) => foretold(info, preset, pick.as_ref().ok().map(Picked::of)),
        },
        // It does not say that of a single format before it is chosen.
        reason: &|_| None,
    };
    let mut offer = Offer::from_inspection(found, &answers)?;
    // A choice of the core has no place for a language yet.
    if let Contents::One {
        sounds, subtitles, ..
    } = &mut offer.contents
        && !info.drm
    {
        sounds.clear();
        subtitles.clear();
    }
    Some(offer)
}

/// The choice in the core's terms. `None` for a choice among several videos,
/// which the core does not take from one download.
pub(super) fn for_core(choice: &Choice) -> Option<CoreChoice> {
    match choice {
        Choice::Preset(preset) => Some(CoreChoice::Selector(selector(*preset))),
        Choice::Format(id) => Some(CoreChoice::Formats(vec![id.clone()])),
        Choice::Items { .. } => None,
    }
}

fn selector(preset: Preset) -> String {
    match preset {
        // The one the core's own pick is made with.
        Preset::Best => DEFAULT_FORMAT.to_owned(),
        Preset::UpTo(lines) => CorePreset::MaxHeight(lines).selector(),
        Preset::Compatible => CorePreset::Compatible.selector(),
        // The core's own takes a whole video where there is no sound on its
        // own. Nobody who asked for sound alone wants that.
        Preset::Audio => "ba".to_owned(),
    }
}

/// What the core takes when nobody chooses: the ids of the formats, and its
/// words for them.
#[derive(Clone, Copy)]
struct Picked<'a> {
    ids: &'a [String],
    label: &'a str,
}

impl<'a> Picked<'a> {
    fn of(pick: &'a FormatPick) -> Self {
        Self {
            ids: &pick.ids,
            label: &pick.label,
        }
    }

    fn take(self) -> Take {
        Take::Formats {
            ids: self.ids.to_vec(),
            container: self.container(),
        }
    }

    /// The file's extension, which the core writes at the end of its label:
    /// "1080p mp4", "audio m4a", "720p mp4, no sound".
    fn container(self) -> Option<String> {
        let label = self.label.split(',').next()?;
        let last = label.split_whitespace().last()?;
        let is_quality = last.ends_with('p') && last.starts_with(|c: char| c.is_ascii_digit());
        let names_none = is_quality || matches!(last, "video" | "audio");
        (!names_none).then(|| last.to_owned())
    }

    /// Whether these formats are to the tools what this pick is. One DASH
    /// manifest says nothing about the tracks of another.
    fn is_like(self, info: &MediaInfo, ids: &[String]) -> bool {
        fn family(codec: &Option<String>) -> Option<String> {
            let name = codec.as_deref()?.split('.').next()?;
            Some(name.to_ascii_lowercase())
        }
        let kind = |id: &String| {
            let format = info.formats.iter().find(|format| format.id == *id)?;
            let codecs = (family(&format.vcodec), family(&format.acodec));
            let manifest = (format.protocol == Protocol::Dash).then_some(&format.url);
            Some((format.kind, format.protocol, &format.ext, codecs, manifest))
        };
        self.ids.len() == ids.len()
            && self.ids.iter().zip(ids).all(|(a, b)| {
                let (a, b) = (kind(a), kind(b));
                a.is_some() && a == b
            })
    }
}

/// What a preset takes, as far as that is sure before it is chosen.
///
/// The core asks the preset's selector about everything but manifests that
/// nobody took apart, and takes what it says if that can be had. A single file
/// always can; a stream, or a picture with its sound, only as the tools here
/// allow. It has said so for what it picked itself, and the same goes for
/// formats of the same kind.
fn foretold(info: &MediaInfo, preset: Preset, picked: Option<Picked>) -> Take {
    let mut formats: Vec<Format> = info
        .formats
        .iter()
        .filter(|format| !is_whole_manifest(format))
        .cloned()
        .collect();
    // The best of what there is may be sound alone. The others are chosen for
    // the picture, or for not having one.
    let is_wanted = |kind: FormatKind| match preset {
        Preset::Best => true,
        Preset::Audio => kind == FormatKind::AudioOnly,
        Preset::UpTo(_) | Preset::Compatible => kind.has_video(),
    };
    let has_wanted = |formats: &[Format]| formats.iter().any(|format| is_wanted(format.kind));
    if !has_wanted(&info.formats) {
        return Take::Nothing(Reason::not_offered());
    }
    if !has_wanted(&formats) {
        return Take::Nothing(reason(FailureKind::NeedsStreams));
    }
    if !info.formats.iter().any(|format| format.kind.has_audio()) {
        // The whole of a video that has none.
        for format in &mut formats {
            format.kind = FormatKind::Muxed;
        }
    }
    let Ok(selector) = Selector::parse(&selector(preset)) else {
        return Take::Untold;
    };
    let taken = match selector.select(&formats, info.duration_ms) {
        Some(Selection::Single(format)) => vec![format],
        Some(Selection::Merge { video, audio }) => vec![video, audio],
        None => return Take::Untold,
    };
    let ids: Vec<String> = taken.iter().map(|format| format.id.clone()).collect();
    let container = match taken.as_slice() {
        [one] if one.kind == FormatKind::VideoOnly => return Take::Untold,
        // Sound in place of a video is a refusal, or something else.
        [one] if one.kind == FormatKind::AudioOnly && preset != Preset::Audio => {
            return Take::Untold;
        }
        [one] if one.protocol == Protocol::Http => None,
        _ => match picked.filter(|pick| pick.is_like(info, &ids)) {
            Some(pick) => pick.container(),
            None => return Take::Untold,
        },
    };
    Take::Formats { ids, container }
}

/// What a row says about why it can't be chosen.
fn reason(kind: FailureKind) -> Reason {
    match kind {
        FailureKind::NeedsFfmpeg => Reason::NeedsFfmpeg,
        FailureKind::Drm => Reason::Protected,
        FailureKind::NeedsStreams => Reason::Other("Not supported yet".into()),
        FailureKind::Other => Reason::not_offered(),
        kind if is_for_now(kind) => Reason::Other("Can’t be reached now".into()),
        _ => Reason::Other("Can’t be downloaded".into()),
    }
}

/// What becomes of the sheet when the core does not take its choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The choice can't be had, and another may be. The first is for its
    /// row, the second for the top of the sheet.
    PickAnother(Reason, &'static str),
    /// What the sheet shows is not what the page offers by now.
    ReadAgain,
    /// There is nothing left to choose for, for this reason.
    Over(String),
}

pub(super) fn refusal(error: &CoreError) -> Refusal {
    match error {
        CoreError::Failed(why) => match why.kind {
            FailureKind::LinkExpired | FailureKind::FormatGone => Refusal::ReadAgain,
            kind => Refusal::PickAnother(reason(kind), pick_another(kind)),
        },
        CoreError::InvalidFormat(_) => Refusal::ReadAgain,
        CoreError::NotAllowed(_) => {
            Refusal::Over("This download doesn’t wait for a quality any more.".to_owned())
        }
        other => Refusal::Over(words::error_text(other)),
    }
}

fn pick_another(kind: FailureKind) -> &'static str {
    match kind {
        FailureKind::NeedsFfmpeg => {
            "This quality needs ffmpeg, and it isn’t installed. Pick another one."
        }
        FailureKind::NeedsStreams => "The app can’t download this quality yet. Pick another one.",
        FailureKind::Drm => {
            "This quality is DRM-protected and can’t be downloaded. Pick another one."
        }
        FailureKind::Other => "This quality isn’t offered for this video. Pick another one.",
        kind if is_for_now(kind) => "This quality can’t be reached right now. Pick another one.",
        _ => "The app can’t download this quality. Pick another one.",
    }
}

#[cfg(test)]
mod tests {
    use allmedia_core::{Headers, JobId, Url};

    use super::*;

    fn link(path: &str) -> Url {
        Url::parse("https://videos.example/")
            .unwrap()
            .join(path)
            .unwrap()
    }

    fn format(id: &str, kind: FormatKind, height: Option<u32>) -> Format {
        Format {
            id: id.into(),
            kind,
            protocol: Protocol::Http,
            url: link(id),
            track: None,
            ext: match kind {
                FormatKind::AudioOnly => "m4a",
                _ => "mp4",
            }
            .into(),
            vcodec: kind.has_video().then(|| "avc1.640028".into()),
            acodec: kind.has_audio().then(|| "mp4a.40.2".into()),
            width: None,
            height,
            fps: None,
            tbr_kbps: None,
            filesize: Some(1000),
            language: None,
            note: None,
            http_headers: Headers::default(),
        }
    }

    fn muxed(id: &str, height: u32) -> Format {
        format(id, FormatKind::Muxed, Some(height))
    }

    fn media(formats: Vec<Format>) -> MediaInfo {
        MediaInfo {
            extractor: "test".into(),
            id: "1".into(),
            title: "A talk".into(),
            webpage_url: link("watch/1"),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            formats,
            subtitles: Vec::new(),
            http_headers: Headers::default(),
            drm: false,
            is_live: false,
        }
    }

    /// A track of the manifest at this link.
    fn track(manifest: &str, kind: FormatKind, height: Option<u32>) -> Format {
        let id = format!("{manifest} {kind:?} {height:?}");
        Format {
            protocol: Protocol::Dash,
            url: link(manifest),
            track: Some(id.clone()),
            ..format(&id, kind, height)
        }
    }

    /// Formats of these kinds, one of each.
    fn media_of(formats: &[(Protocol, FormatKind)]) -> MediaInfo {
        let of = |(at, &(protocol, kind)): (usize, &(Protocol, FormatKind))| Format {
            protocol,
            ..format(&at.to_string(), kind, None)
        };
        media(formats.iter().enumerate().map(of).collect())
    }

    #[test]
    fn nothing_can_be_had_where_no_whole_stream_can() {
        // Streams that only ffmpeg can put together, or that are protected:
        // the core has tried each.
        let streams = media_of(&[
            (Protocol::Hls, FormatKind::Muxed),
            (Protocol::Hls, FormatKind::Muxed),
            (Protocol::Dash, FormatKind::VideoOnly),
        ]);
        assert!(is_out_of_reach(&streams, FailureKind::NeedsFfmpeg));
        assert!(is_out_of_reach(&media(Vec::new()), FailureKind::NoMedia));
        // Or that have no sound at all, or no picture.
        for kind in [FormatKind::VideoOnly, FormatKind::AudioOnly] {
            let alike = media_of(&[(Protocol::Hls, kind); 2]);
            assert!(is_out_of_reach(&alike, FailureKind::NeedsFfmpeg));
            // It does not take these in place of what it can't read. So
            // nobody has asked whether they can be had.
            let other = match kind {
                FormatKind::VideoOnly => FormatKind::AudioOnly,
                _ => FormatKind::VideoOnly,
            };
            let beside = media_of(&[(Protocol::Hls, kind), (Protocol::Dash, other)]);
            assert!(!is_out_of_reach(&beside, FailureKind::NeedsStreams));
        }
        // It can't join these, but may take one of them.
        let parts = media_of(&[
            (Protocol::Hls, FormatKind::VideoOnly),
            (Protocol::Hls, FormatKind::AudioOnly),
        ]);
        assert!(!is_out_of_reach(&parts, FailureKind::NeedsFfmpeg));
        // Of a live page it takes no stream, whatever is in it.
        let live = MediaInfo {
            is_live: true,
            ..parts
        };
        assert!(is_out_of_reach(&live, FailureKind::Unsupported));
    }

    #[test]
    fn a_file_can_be_had_whatever_became_of_the_streams() {
        let mut info = media_of(&[
            (Protocol::Hls, FormatKind::Muxed),
            (Protocol::Http, FormatKind::Muxed),
        ]);
        for why in [
            FailureKind::Network,
            FailureKind::Server,
            FailureKind::RateLimited,
            FailureKind::Drm,
            FailureKind::Other,
        ] {
            assert!(!is_out_of_reach(&info, why), "{why:?}");
        }
        info.is_live = true;
        assert!(!is_out_of_reach(&info, FailureKind::Unsupported));
        // Under protection there is nothing, whatever it is.
        info.drm = true;
        assert!(is_out_of_reach(&info, FailureKind::Drm));
    }

    #[test]
    fn a_server_that_does_not_answer_says_nothing_of_the_other_streams() {
        const STREAM: (Protocol, FormatKind) = (Protocol::Hls, FormatKind::Muxed);
        for why in [
            FailureKind::Network,
            FailureKind::Server,
            FailureKind::RateLimited,
        ] {
            assert!(!is_out_of_reach(&media_of(&[STREAM; 2]), why), "{why:?}");
            assert!(is_out_of_reach(&media_of(&[STREAM]), why), "{why:?}");
            // The app can't take the other one at all.
            let dash = (Protocol::Dash, FormatKind::VideoOnly);
            assert!(is_out_of_reach(&media_of(&[STREAM, dash]), why), "{why:?}");

            // Of a manifest the server was asked once, for all its tracks.
            let film = |at| {
                [
                    track(at, FormatKind::VideoOnly, Some(720)),
                    track(at, FormatKind::AudioOnly, None),
                ]
            };
            let one = media(film("film.mpd").to_vec());
            assert!(is_out_of_reach(&one, why), "{why:?}");
            let two = media([film("film.mpd"), film("other.mpd")].concat());
            assert!(!is_out_of_reach(&two, why), "{why:?}");
            let mut beside = media_of(&[STREAM]);
            beside.formats.extend(film("film.mpd"));
            assert!(!is_out_of_reach(&beside, why), "{why:?}");
        }
    }

    /// The ids a preset is sure to take.
    fn told(info: &MediaInfo, preset: Preset, pick: Option<Picked>) -> Option<Vec<String>> {
        match foretold(info, preset, pick) {
            Take::Formats { ids, .. } => Some(ids),
            _ => None,
        }
    }

    #[test]
    fn whole_files_are_told_for_every_preset() {
        let info = media(vec![
            muxed("low", 360),
            muxed("mid", 720),
            muxed("high", 1080),
        ]);
        assert_eq!(told(&info, Preset::UpTo(720), None).unwrap(), ["mid"]);
        assert_eq!(told(&info, Preset::Compatible, None).unwrap(), ["high"]);
    }

    #[test]
    fn a_video_never_passes_for_audio_only() {
        let nothing = |info: &MediaInfo| match foretold(info, Preset::Audio, None) {
            Take::Nothing(reason) => reason,
            other => panic!("{other:?}"),
        };
        let mut info = media(vec![muxed("low", 360), muxed("high", 1080)]);
        assert_eq!(nothing(&info), Reason::not_offered());
        // There is one, in a manifest that nobody could take apart.
        let mut whole = format("whole", FormatKind::AudioOnly, None);
        whole.protocol = Protocol::Dash;
        info.formats.push(whole);
        assert_eq!(nothing(&info), reason(FailureKind::NeedsStreams));
        let sound = format("sound", FormatKind::AudioOnly, None);
        info.formats.push(sound);
        assert_eq!(told(&info, Preset::Audio, None).unwrap(), ["sound"]);

        // Nor when the core is asked: it looks for sound alone.
        let selector = Selector::parse(&selector(Preset::Audio)).unwrap();
        assert!(selector.select(&info.formats[..2], None).is_none());
    }

    #[test]
    fn a_page_of_sound_alone_offers_no_picture() {
        let sound = |id| format(id, FormatKind::AudioOnly, None);
        let mut info = media(vec![sound("low"), sound("high")]);
        let of = |info: &MediaInfo, preset| foretold(info, preset, None);
        for preset in [Preset::UpTo(720), Preset::Compatible] {
            assert_eq!(of(&info, preset), Take::Nothing(Reason::not_offered()));
        }
        assert!(told(&info, Preset::Audio, None).is_some());
        // There is a picture, in a manifest that nobody could take apart.
        let mut whole = format("whole", FormatKind::VideoOnly, Some(720));
        whole.protocol = Protocol::Dash;
        info.formats.push(whole);
        let later = Take::Nothing(reason(FailureKind::NeedsStreams));
        for preset in [Preset::UpTo(720), Preset::Compatible] {
            assert_eq!(of(&info, preset), later);
        }
        assert!(told(&info, Preset::Audio, None).is_some());
    }

    #[test]
    fn what_has_to_be_joined_is_told_only_as_the_core_joins_it() {
        let video = |id, height| format(id, FormatKind::VideoOnly, Some(height));
        let sound = format("sound", FormatKind::AudioOnly, None);
        let info = media(vec![video("low", 720), video("high", 1080), sound]);
        // Nobody has said that anything can join them.
        assert_eq!(
            foretold(&info, Preset::UpTo(720), None),
            Take::Untold,
            "no ffmpeg, no word"
        );
        let pick = ["high".to_owned(), "sound".to_owned()];
        let pick = Picked {
            ids: &pick,
            label: "1080p mp4",
        };
        assert_eq!(
            foretold(&info, Preset::UpTo(720), Some(pick)),
            Take::Formats {
                ids: vec!["low".into(), "sound".into()],
                container: Some("mp4".into())
            }
        );
        // Sound alone is a file and needs nobody.
        assert_eq!(told(&info, Preset::Audio, None).unwrap(), ["sound"]);

        // Another codec is another matter.
        let mut info = info;
        info.formats[0].vcodec = Some("vp09.00".into());
        assert_eq!(foretold(&info, Preset::UpTo(720), Some(pick)), Take::Untold);
    }

    #[test]
    fn a_stream_is_told_only_when_the_core_took_one_like_it() {
        let mut formats = vec![muxed("low", 720), muxed("high", 1080)];
        for format in &mut formats {
            format.protocol = Protocol::Hls;
        }
        let info = media(formats);
        assert_eq!(told(&info, Preset::UpTo(720), None), None);
        let pick = Picked {
            ids: &["high".to_owned()],
            label: "1080p mp4",
        };
        assert_eq!(told(&info, Preset::UpTo(720), Some(pick)).unwrap(), ["low"]);
    }

    #[test]
    fn the_tracks_of_a_manifest_count_like_other_streams() {
        let (picture, voice) = (FormatKind::VideoOnly, FormatKind::AudioOnly);
        let [high, low, sound] = [
            track("film.mpd", picture, Some(1080)),
            track("film.mpd", picture, Some(720)),
            track("film.mpd", voice, None),
        ];
        let ids = |formats: [&Format; 2]| formats.map(|format| format.id.clone());
        let page = |formats: &[&Format]| media(formats.iter().copied().cloned().collect());
        let info = page(&[&high, &low, &sound]);
        // Each can be chosen. What it takes is sure when the core took its
        // like, and that is not so for sound alone.
        for preset in [Preset::UpTo(720), Preset::Compatible, Preset::Audio] {
            assert_eq!(foretold(&info, preset, None), Take::Untold, "{preset:?}");
        }
        let pick = ids([&high, &sound]);
        let pick = Some(Picked {
            ids: &pick,
            label: "1080p mp4",
        });
        let lower = ids([&low, &sound]);
        assert_eq!(told(&info, Preset::UpTo(720), pick).unwrap(), lower);
        assert_eq!(foretold(&info, Preset::Audio, pick), Take::Untold);

        // Another manifest is another matter.
        let other = track("other.mpd", picture, Some(720));
        let info = page(&[&high, &other, &sound]);
        assert_eq!(foretold(&info, Preset::UpTo(720), pick), Take::Untold);
    }

    #[test]
    fn what_the_core_leaves_out_is_not_told() {
        let mut dash = muxed("dash", 720);
        dash.protocol = Protocol::Dash;
        let info = media(vec![dash, muxed("file", 360)]);
        assert_eq!(told(&info, Preset::UpTo(720), None).unwrap(), ["file"]);
        // A silent picture where there is sound is a refusal of the core.
        let mut whole = format("sound", FormatKind::AudioOnly, None);
        whole.protocol = Protocol::Dash;
        let silent = format("silent", FormatKind::VideoOnly, Some(720));
        let info = media(vec![silent.clone(), whole]);
        assert_eq!(foretold(&info, Preset::UpTo(720), None), Take::Untold);
        // Where there is none it is the whole video.
        let info = media(vec![silent]);
        assert_eq!(told(&info, Preset::UpTo(720), None).unwrap(), ["silent"]);
        assert_eq!(
            foretold(&info, Preset::Audio, None),
            Take::Nothing(Reason::not_offered())
        );
    }

    #[test]
    fn the_file_type_is_read_from_the_label() {
        for (label, ext) in [
            ("1080p mp4", Some("mp4")),
            ("audio m4a", Some("m4a")),
            ("720p mp4, no sound", Some("mp4")),
            ("webm", Some("webm")),
            ("1080p", None),
            ("video", None),
            ("audio", None),
            ("", None),
        ] {
            let pick = Picked { ids: &[], label };
            assert_eq!(pick.container().as_deref(), ext, "{label}");
        }
    }

    #[test]
    fn a_sheet_begins_with_the_default_and_a_preset_can_become_it() {
        for height in [2160, 1080, 720, 480] {
            let default = Quality::UpTo(height);
            assert!(presets(&default).contains(&Preset::UpTo(height)));
        }
        for preset in presets(&Quality::Best) {
            let own = super::default(preset);
            assert_eq!(super::preset(&own), preset);
            assert!(presets(&own).contains(&preset));
        }
        // It has no row, and the best is what it is most likely near.
        let own = Quality::Selector("22".into());
        assert_eq!(super::preset(&own), Preset::Best);
    }

    #[test]
    fn every_preset_is_a_selector_the_core_reads() {
        for preset in presets(&Quality::Best) {
            let Some(CoreChoice::Selector(text)) = for_core(&Choice::Preset(preset)) else {
                panic!("{preset:?}");
            };
            assert!(Selector::parse(&text).is_ok(), "{text}");
        }
        assert_eq!(
            for_core(&Choice::Format("18".into())),
            Some(CoreChoice::Formats(vec!["18".into()]))
        );
        let several = Choice::Items {
            items: vec![0],
            preset: Preset::Best,
        };
        assert_eq!(for_core(&several), None);
    }

    #[test]
    fn a_refusal_says_what_to_do_next() {
        let not_waiting = refusal(&CoreError::NotAllowed("it isn't waiting"));
        assert!(matches!(not_waiting, Refusal::Over(_)));
        let gone = refusal(&CoreError::NoSuchJob(JobId::new()));
        assert!(matches!(gone, Refusal::Over(_)));
        let unknown = refusal(&CoreError::InvalidFormat("no format \"22\"".into()));
        assert_eq!(unknown, Refusal::ReadAgain);
        for kind in [
            FailureKind::NeedsFfmpeg,
            FailureKind::NeedsStreams,
            FailureKind::Drm,
            FailureKind::Other,
            FailureKind::NoMedia,
            FailureKind::Network,
        ] {
            let text = pick_another(kind);
            assert!(text.ends_with("Pick another one."), "{text}");
            assert!(
                !text.contains('\'') && text.chars().count() <= 100,
                "{text}"
            );
        }
        assert_eq!(reason(FailureKind::NeedsFfmpeg), Reason::NeedsFfmpeg);
        assert_eq!(reason(FailureKind::Drm), Reason::Protected);
    }
}
