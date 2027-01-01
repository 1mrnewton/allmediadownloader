//! What a format sheet offers, as plain data, and how it is made from what
//! the core found behind a link.
//!
//! Nothing here chooses a format. What a preset would take from a video, and
//! which formats the app can download at all, is told by the caller
//! ([`Answers`]); this module only puts it into rows.

use std::{cmp::Reverse, path::Path, rc::Rc, sync::Arc, time::Duration};

use allmedia_core::{
    Format, FormatKind, Inspection, LeftOut, LeftOutReason, MediaInfo, Playlist, PlaylistEntry, Url,
};
use gpui::SharedString;

use super::{
    choice::Choice,
    links,
    names::{Names, has_file_name},
    words,
};
use crate::format;

/// The qualities a person can ask for without knowing about formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preset {
    Best,
    /// The best that is not over this many lines on its short side.
    UpTo(u32),
    /// Plays on the most devices.
    Compatible,
    Audio,
}

/// A size in bytes, and how well it is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Size {
    /// The site states it.
    Exact(u64),
    /// Worked out from the bitrate and the length.
    About(u64),
    Unknown,
}

impl Size {
    fn of(format: &Format, duration_ms: Option<u64>) -> Self {
        // A site that has no size to tell may write a zero.
        if let Some(size) = format.filesize.filter(|size| *size > 0) {
            return Self::Exact(size);
        }
        let mut unsized_format = format.clone();
        unsized_format.filesize = None;
        match unsized_format.estimated_size(duration_ms) {
            Some(size) if size > 0 => Self::About(size),
            _ => Self::Unknown,
        }
    }

    /// Both together. It is as uncertain as the less certain one.
    pub(super) fn plus(self, other: Self) -> Self {
        match (self, other) {
            (Self::Exact(a), Self::Exact(b)) => Self::Exact(a.saturating_add(b)),
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::Exact(a) | Self::About(a), Self::Exact(b) | Self::About(b)) => {
                Self::About(a.saturating_add(b))
            }
        }
    }

    pub(super) fn bytes(self) -> Option<u64> {
        match self {
            Self::Exact(bytes) | Self::About(bytes) => Some(bytes),
            Self::Unknown => None,
        }
    }
}

/// Why a row can't be chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    NeedsFfmpeg,
    Protected,
    /// In plain words: "Not offered for this video", "Private".
    Other(SharedString),
}

impl Reason {
    pub(crate) fn not_offered() -> Self {
        Self::Other("Not offered for this video".into())
    }

    /// It may be otherwise in a minute.
    pub(crate) fn not_reached() -> Self {
        Self::Other("Can’t be reached now".into())
    }

    pub(crate) fn cannot() -> Self {
        Self::Other("Can’t be downloaded".into())
    }

    /// Why an item is not in its list.
    fn of_left_out(reason: LeftOutReason) -> Self {
        use LeftOutReason as Why;
        match reason {
            Why::Protected => Self::Protected,
            Why::NoAnswer | Why::ServerError => Self::not_reached(),
            Why::Refused => Self::Other("Refused by the site".into()),
            Why::Gone => Self::Other("Not there any more".into()),
            _ => Self::cannot(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Offer {
    /// `None` for videos that only came together by being added together.
    pub(crate) title: Option<SharedString>,
    pub(crate) uploader: Option<SharedString>,
    /// The site, or the sites, in words.
    pub(crate) host: Option<SharedString>,
    /// The browser the link was caught in, by its name.
    pub(crate) caught_in: Option<SharedString>,
    /// What else the page of a single video has, and why it is not here. Of a
    /// list, it stands in the list, and of the page of one of several links at
    /// its video ([`VideoOffer::left_out`]).
    pub(crate) left_out: Option<SharedString>,
    /// The file with the picture of a video, which is the caller's to get. It
    /// may come later ([`super::FormatSheet::set_picture`]).
    pub(crate) picture: Option<Arc<Path>>,
    /// None for a list of files, which have no qualities.
    pub(crate) presets: Vec<PresetOffer>,
    pub(crate) contents: Contents,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Contents {
    One {
        duration: Option<Duration>,
        /// Best first.
        formats: Vec<FormatOffer>,
        /// Shown when there is more than one.
        sounds: Vec<SoundOffer>,
        subtitles: Vec<SubtitleOffer>,
    },
    Several(Vec<VideoOffer>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PresetOffer {
    pub(crate) preset: Preset,
    /// What it gives, without the size: "1080p · MP4". Empty for several
    /// videos, of which each gets its own, and when it is not known.
    pub(crate) facts: SharedString,
    pub(crate) size: Size,
    /// `None` when it can be chosen.
    pub(crate) reason: Option<Reason>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FormatOffer {
    /// Tells two formats apart that have one link and differ in their track.
    pub(crate) id: String,
    /// "1080p60". Sound has none.
    pub(crate) quality: Option<SharedString>,
    pub(crate) kind: FormatKind,
    /// "MP4 · H.264 · AAC", or the whole name of the file.
    pub(crate) format: SharedString,
    /// The names its own is one of, where that is all there is to tell it by.
    pub(crate) names: Option<Rc<Names>>,
    pub(crate) bitrate_kbps: Option<u32>,
    pub(crate) size: Size,
    pub(crate) reason: Option<Reason>,
}

impl FormatOffer {
    /// Whether the two can't be told apart, because the page says nothing of
    /// either.
    fn looks_like(&self, other: &Self) -> bool {
        let unknown = |of: &Self| {
            of.quality.is_none() && of.bitrate_kbps.is_none() && of.size == Size::Unknown
        };
        let is_named = self.names.is_some() || other.names.is_some();
        unknown(self)
            && unknown(other)
            && !is_named
            && self.kind == other.kind
            && self.format == other.format
    }
}

/// A language the video is spoken in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SoundOffer {
    /// BCP 47.
    pub(crate) lang: String,
    pub(crate) original: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubtitleOffer {
    /// BCP 47.
    pub(crate) lang: String,
    /// Written by a machine.
    pub(crate) automatic: bool,
}

/// One of several videos.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VideoOffer {
    /// What the answer calls it by: its place among the entries of a list, or
    /// among the links that were added together. What a list could not hold
    /// has none.
    pub(crate) item: Option<usize>,
    /// Finds the video again when the page has been read once more.
    pub(crate) key: String,
    pub(crate) title: SharedString,
    /// The whole link, without its login and its query, when that is all that
    /// is known of it. Its title is a part of it then.
    pub(crate) link: Option<SharedString>,
    pub(crate) duration: Option<Duration>,
    /// The site, where not all of them are of one.
    pub(crate) host: Option<SharedString>,
    /// What each preset gives, in the order of the offer's presets. Empty
    /// when nothing is known about the video but its link.
    pub(crate) fits: Vec<Fit>,
    /// Why it can't be had at all.
    pub(crate) reason: Option<Reason>,
    /// What else its own page has, and why that is not here.
    pub(crate) left_out: Option<SharedString>,
}

impl VideoOffer {
    /// Why it can't be had, in the quality of this preset if there is one.
    pub(super) fn why_not(&self, preset: Option<usize>) -> Option<&Reason> {
        let of_preset = || self.fits.get(preset?)?.reason.as_ref();
        self.reason.as_ref().or_else(of_preset)
    }
}

/// What a preset gives of one of several videos.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fit {
    pub(crate) size: Size,
    /// `None` when it can be had.
    pub(crate) reason: Option<Reason>,
}

/// What a preset takes from one video.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Take {
    Formats {
        /// One format, or a picture and a sound that are joined.
        ids: Vec<String>,
        /// The extension of the file they become, when it is not that of the
        /// first one.
        container: Option<String>,
    },
    /// It can be chosen, and nobody can say yet what it would take. The row
    /// tells nothing then, rather than something that may be wrong.
    Untold,
    Nothing(Reason),
}

/// What the caller knows and this module does not.
pub(crate) struct Answers<'a> {
    /// The presets, in the order of their rows. None for a list of files.
    pub(crate) presets: &'a [Preset],
    pub(crate) takes: &'a dyn Fn(&MediaInfo, Preset) -> Take,
    /// Why the app can't download a format, if it can't.
    pub(crate) reason: &'a dyn Fn(&Format) -> Option<Reason>,
}

impl Offer {
    /// The offer for what is behind one link. `None` for an ordinary file:
    /// there is nothing to choose.
    pub(crate) fn from_inspection(found: &Inspection, answers: &Answers) -> Option<Self> {
        match found {
            Inspection::Media { info, .. } => Some(Self::from_media(info, answers)),
            Inspection::Playlist(list) => Some(Self::from_playlist(list, answers)),
            _ => None,
        }
    }

    pub(crate) fn from_media(info: &MediaInfo, answers: &Answers) -> Self {
        let reason = |format: &Format| match info.drm {
            true => Some(Reason::Protected),
            false => (answers.reason)(format),
        };
        let several_sounds = sounds(info).len() > 1;
        // Of equals the core takes the last one, so that stands first.
        let mut formats: Vec<&Format> = info.formats.iter().rev().collect();
        formats.sort_by_key(|format| Reverse(rank(format)));
        let rows = formats.iter().map(|format| FormatOffer {
            id: format.id.clone(),
            quality: quality(format).map(Into::into),
            kind: format.kind,
            format: words::format_facts(format, several_sounds).into(),
            names: None,
            bitrate_kbps: format.tbr_kbps.filter(|kbps| *kbps > 0),
            size: Size::of(format, info.duration_ms),
            reason: reason(format),
        });
        let rows = rows.collect();
        Self {
            title: Some(title(info)),
            uploader: info.uploader.as_ref().and_then(|by| one_line(&by.name)),
            host: host(info.webpage_url.as_str()),
            caught_in: None,
            left_out: words::left_out(&info.left_out).map(Into::into),
            picture: None,
            presets: answers
                .presets
                .iter()
                .map(|preset| preset_offer(info, *preset, answers))
                .collect(),
            contents: Contents::One {
                duration: duration(info),
                formats: told_apart(rows, &formats),
                sounds: sounds(info),
                subtitles: subtitles(info),
            },
        }
    }

    /// The offer for a list: its entries, and in their places those that could
    /// not be had.
    pub(crate) fn from_playlist(list: &Playlist, answers: &Answers) -> Self {
        let mut videos = Vec::with_capacity(list.entries.len() + list.left_out.len());
        let mut left_out: Vec<&LeftOut> = list.left_out.iter().collect();
        left_out.sort_by_key(|gone| gone.index);
        let mut left_out = left_out.into_iter().peekable();
        let links = list.entries.iter().filter_map(|entry| match entry {
            PlaylistEntry::Url { url, .. } => Some(url),
            PlaylistEntry::Media(_) => None,
        });
        let mut titles = links::titles(&links.collect::<Vec<_>>()).into_iter();
        for (item, entry) in list.entries.iter().enumerate() {
            while let Some(gone) = left_out.next_if(|gone| gone.index <= videos.len()) {
                videos.push(missing(gone));
            }
            let video = match entry {
                PlaylistEntry::Media(info) => video_offer(info, answers),
                PlaylistEntry::Url { url, title, .. } => {
                    unread(url, title.as_deref(), titles.next())
                }
            };
            videos.push(VideoOffer {
                item: Some(item),
                ..video
            });
        }
        videos.extend(left_out.map(missing));
        let infos = || {
            list.entries.iter().map(|entry| match entry {
                PlaylistEntry::Media(info) => Some(&**info),
                PlaylistEntry::Url { .. } => None,
            })
        };
        Self {
            title: list.title.as_deref().and_then(one_line),
            uploader: common_uploader(infos()),
            host: host(list.webpage_url.as_str()),
            ..Self::of_several(videos, answers.presets)
        }
    }

    /// Whether there would be more to choose from with ffmpeg.
    pub(crate) fn wants_ffmpeg(&self) -> bool {
        self.reasons()
            .any(|reason| *reason == Some(Reason::NeedsFfmpeg))
    }

    /// Whether nothing at all can be downloaded, and with ffmpeg something
    /// could.
    pub(crate) fn lacks_ffmpeg(&self) -> bool {
        let has_none = match &self.contents {
            Contents::One { .. } => self.reasons().all(Option::is_some),
            Contents::Several(_) => !self.has_some(),
        };
        has_none && self.wants_ffmpeg()
    }

    /// Why each thing that could be chosen can't be.
    fn reasons(&self) -> impl Iterator<Item = &Option<Reason>> {
        // Of several videos each has its own reasons, and the presets none.
        let is_one = matches!(self.contents, Contents::One { .. });
        let presets = self.presets.iter().filter(move |_| is_one);
        let formats = self.formats().iter().map(|format| &format.reason);
        let videos = self.videos().iter().flat_map(|video| {
            let fits = video.fits.iter().map(|fit| &fit.reason);
            fits.chain([&video.reason])
        });
        presets
            .map(|preset| &preset.reason)
            .chain(formats)
            .chain(videos)
    }

    /// One offer for the videos of several links, each of which has its own,
    /// with the same presets. The first of a pair finds the link again.
    pub(crate) fn from_batch<'a>(links: impl IntoIterator<Item = (String, &'a Self)>) -> Self {
        let mut presets = Vec::new();
        let videos = links.into_iter().enumerate().map(|(item, (key, link))| {
            if item == 0 {
                presets = link.presets.iter().map(|offered| offered.preset).collect();
            }
            link.as_one_of_several(item, key)
        });
        let videos: Vec<_> = videos.collect();
        Self {
            host: hosts(&videos),
            ..Self::of_several(videos, &presets)
        }
    }

    /// This one video among others.
    fn as_one_of_several(&self, item: usize, key: String) -> VideoOffer {
        let duration = match &self.contents {
            Contents::One { duration, .. } => *duration,
            Contents::Several(_) => None,
        };
        let presets = self.presets.iter().map(|offered| &offered.reason);
        let formats = self.formats().iter().map(|format| &format.reason);
        VideoOffer {
            item: Some(item),
            key,
            title: self.title.clone().unwrap_or_default(),
            link: None,
            duration,
            host: self.host.clone(),
            fits: self
                .presets
                .iter()
                .map(|offered| Fit {
                    size: offered.size,
                    reason: offered.reason.clone(),
                })
                .collect(),
            reason: common(presets.chain(formats)),
            left_out: self.left_out.clone(),
        }
    }

    fn of_several(videos: Vec<VideoOffer>, presets: &[Preset]) -> Self {
        Self {
            title: None,
            uploader: None,
            host: None,
            caught_in: None,
            left_out: None,
            picture: None,
            presets: presets
                .iter()
                .enumerate()
                .map(|(ix, preset)| PresetOffer {
                    preset: *preset,
                    facts: SharedString::default(),
                    size: Size::Unknown,
                    reason: none_has(&videos, ix),
                })
                .collect(),
            contents: Contents::Several(videos),
        }
    }

    /// Whether this is for several videos, not for one.
    pub(crate) fn is_for_several(&self) -> bool {
        matches!(self.contents, Contents::Several(_))
    }

    /// Whether these are plain files: a shared folder, a release.
    pub(crate) fn is_of_files(&self) -> bool {
        self.is_for_several() && self.presets.is_empty()
    }

    /// Whether any of several videos can be had, with one preset or another.
    pub(crate) fn has_some(&self) -> bool {
        let can = |video: &VideoOffer, preset| video.why_not(preset).is_none();
        let mut videos = self.videos().iter();
        if self.is_of_files() {
            return videos.any(|file| can(file, None));
        }
        let presets = || (0..self.presets.len()).map(Some);
        videos.any(|video| presets().any(|preset| can(video, preset)))
    }

    /// Whether these are the videos of several links.
    pub(super) fn is_batch(&self) -> bool {
        self.videos().iter().any(|video| video.host.is_some())
    }

    /// Of several videos only these are left, as the answer calls them.
    pub(super) fn keep(&mut self, items: &[usize]) {
        // The site of a list stays what it is.
        let is_batch = self.is_batch();
        let Contents::Several(videos) = &mut self.contents else {
            return;
        };
        videos.retain(|video| video.item.is_some_and(|item| items.contains(&item)));
        if is_batch {
            self.host = hosts(videos);
        }
    }

    /// Notes why one of several videos can't be had with a preset after all.
    pub(super) fn bar_video(&mut self, item: usize, preset: usize, reason: Reason) {
        let Contents::Several(videos) = &mut self.contents else {
            return;
        };
        let mut videos = videos.iter_mut();
        if let Some(video) = videos.find(|video| video.item == Some(item))
            && let Some(fit) = video.fits.get_mut(preset)
        {
            fit.reason = Some(reason);
        }
    }

    /// Notes why `choice` can't be had after all, in its row. Returns whether
    /// it has one.
    pub(super) fn bar(&mut self, choice: &Choice, reason: Reason) -> bool {
        let row = match (choice, &mut self.contents) {
            (Choice::Preset(preset), _) => {
                let mut presets = self.presets.iter_mut();
                let offered = presets.find(|offered| offered.preset == *preset);
                offered.map(|offered| &mut offered.reason)
            }
            (Choice::Format(id), Contents::One { formats, .. }) => {
                let format = formats.iter_mut().find(|format| format.id == *id);
                format.map(|format| &mut format.reason)
            }
            // It is of several videos, and any of them can be the reason.
            (Choice::Format(_), Contents::Several(_)) | (Choice::Items { .. }, _) => None,
        };
        match row {
            Some(why) => {
                *why = Some(reason);
                true
            }
            None => false,
        }
    }

    pub(super) fn is_several(&self) -> bool {
        matches!(self.contents, Contents::Several(_))
    }

    pub(super) fn formats(&self) -> &[FormatOffer] {
        match &self.contents {
            Contents::One { formats, .. } => formats,
            Contents::Several(_) => &[],
        }
    }

    /// Those of the sound and those of the subtitles.
    pub(super) fn languages(&self) -> (&[SoundOffer], &[SubtitleOffer]) {
        match &self.contents {
            Contents::One {
                sounds, subtitles, ..
            } => (sounds, subtitles),
            Contents::Several(_) => (&[], &[]),
        }
    }

    pub(crate) fn videos(&self) -> &[VideoOffer] {
        match &self.contents {
            Contents::One { .. } => &[],
            Contents::Several(videos) => videos,
        }
    }
}

fn preset_offer(info: &MediaInfo, preset: Preset, answers: &Answers) -> PresetOffer {
    let bare = |reason| PresetOffer {
        preset,
        facts: SharedString::default(),
        size: Size::Unknown,
        reason,
    };
    let none = |reason| bare(Some(reason));
    if info.drm {
        return none(Reason::Protected);
    }
    match (answers.takes)(info, preset) {
        Take::Nothing(reason) => none(reason),
        Take::Untold => bare(None),
        Take::Formats { ids, container } => {
            let Some(formats) = by_id(info, &ids) else {
                return none(Reason::not_offered());
            };
            PresetOffer {
                preset,
                facts: preset_facts(&formats, container.as_deref()).into(),
                size: size_of_all(&formats, info.duration_ms),
                reason: None,
            }
        }
    }
}

/// The formats with these ids, or `None` when one is missing or there are
/// none.
fn by_id<'a>(info: &'a MediaInfo, ids: &[String]) -> Option<Vec<&'a Format>> {
    let found = ids
        .iter()
        .map(|id| info.formats.iter().find(|format| format.id == *id))
        .collect::<Option<Vec<_>>>()?;
    (!found.is_empty()).then_some(found)
}

fn size_of_all(formats: &[&Format], duration_ms: Option<u64>) -> Size {
    formats
        .iter()
        .map(|format| Size::of(format, duration_ms))
        .reduce(Size::plus)
        .unwrap_or(Size::Unknown)
}

/// "1080p · MP4", or for a sound "M4A · 128 kbps".
fn preset_facts(formats: &[&Format], container: Option<&str>) -> String {
    let picture = formats.iter().find(|format| format.kind.has_video());
    let extension = container
        .or(formats.first().map(|format| format.ext.as_str()))
        .and_then(words::container);
    let facts = match picture {
        Some(format) => [quality(format), extension],
        None => {
            let kbps = formats.first().and_then(|format| format.tbr_kbps);
            [extension, kbps.filter(|kbps| *kbps > 0).map(words::bitrate)]
        }
    };
    words::joined(facts.into_iter().flatten())
}

fn video_offer(info: &MediaInfo, answers: &Answers) -> VideoOffer {
    let reason = if info.drm {
        Some(Reason::Protected)
    } else if info.formats.is_empty() {
        Some(Reason::Other("Nothing to download".into()))
    } else {
        let reasons: Vec<_> = info.formats.iter().map(answers.reason).collect();
        common(reasons.iter())
    };
    let fits = answers.presets.iter().map(|preset| {
        let offered = preset_offer(info, *preset, answers);
        Fit {
            size: offered.size,
            reason: offered.reason,
        }
    });
    VideoOffer {
        item: None,
        // The items of one post share its link.
        key: format!("{} {}", info.webpage_url, info.id),
        title: title(info),
        link: None,
        duration: duration(info),
        host: None,
        fits: fits.collect(),
        reason,
        left_out: words::left_out(&info.left_out).map(Into::into),
    }
}

/// An item of a list that was not read yet: what the list calls it, or else its
/// link, is all there is to show.
fn unread(url: &Url, name: Option<&str>, title: Option<links::Title>) -> VideoOffer {
    let (title, link) = title.map(|title| (title.short, title.whole)).unzip();
    let title = name.and_then(one_line).or(title);
    VideoOffer {
        item: None,
        key: url.to_string(),
        title: title.unwrap_or_default(),
        link,
        duration: None,
        host: None,
        fits: Vec::new(),
        reason: None,
        left_out: None,
    }
}

/// An item that is part of a list and could not be had. Nothing is known of
/// it but that.
fn missing(gone: &LeftOut) -> VideoOffer {
    VideoOffer {
        item: None,
        key: gone.id.clone(),
        title: "Title unknown".into(),
        link: None,
        duration: None,
        host: None,
        fits: Vec::new(),
        reason: Some(Reason::of_left_out(gone.reason)),
        left_out: None,
    }
}

/// Why something is out of reach, which it is only when all of its parts are.
fn common<'a>(mut reasons: impl Iterator<Item = &'a Option<Reason>>) -> Option<Reason> {
    let first = reasons.next()?.as_ref()?;
    reasons
        .all(|reason| reason.is_some())
        .then(|| first.clone())
}

/// Why none of these videos can be had with this preset. `None` when one can,
/// or when none can be had with any.
fn none_has(videos: &[VideoOffer], preset: usize) -> Option<Reason> {
    let there = videos.iter().filter(|video| video.reason.is_none());
    let mut whys = there.map(|video| video.why_not(Some(preset)));
    let first = whys.next()??;
    let mut is_one = true;
    for why in whys {
        is_one &= why? == first;
    }
    Some(match first {
        _ if !is_one => Reason::cannot(),
        first if *first == Reason::not_offered() => {
            Reason::Other("Not offered for these videos".into())
        }
        first => first.clone(),
    })
}

/// The sites of these videos, in words.
fn hosts(videos: &[VideoOffer]) -> Option<SharedString> {
    let mut hosts: Vec<SharedString> = Vec::new();
    for host in videos.iter().filter_map(|video| video.host.as_ref()) {
        if !hosts.contains(host) {
            hosts.push(host.clone());
        }
    }
    words::hosts(&hosts)
}

/// Where a format stands in the table: pictures before sounds, then the
/// larger picture, the smoother one, the one that has its sound with it, and
/// the higher bitrate.
fn rank(format: &Format) -> impl Ord + use<> {
    (
        format.kind.has_video(),
        short_side(format),
        frame_rate(format),
        format.kind == FormatKind::Muxed,
        format.tbr_kbps,
        format.filesize,
    )
}

/// The frame's short side, which is what people call a video's quality
/// whichever way up it is.
fn short_side(format: &Format) -> Option<u32> {
    let side = match (format.width, format.height) {
        (Some(width), Some(height)) => width.min(height),
        (_, height) => height?,
    };
    (side > 0).then_some(side)
}

/// The frame rate, when it is over the usual one and so worth naming.
fn frame_rate(format: &Format) -> Option<u32> {
    const USUAL: f32 = 30.;
    let fps = format.fps.filter(|fps| fps.is_finite())?.round();
    (fps > USUAL).then_some(fps as u32)
}

/// "1080p", "1080p60".
fn quality(format: &Format) -> Option<String> {
    if !format.kind.has_video() {
        return None;
    }
    let side = short_side(format)?;
    Some(match frame_rate(format) {
        Some(fps) => format!("{side}p{fps}"),
        None => format!("{side}p"),
    })
}

/// The rows of these formats. Those that would look the same go by the names
/// of their files.
fn told_apart(mut rows: Vec<FormatOffer>, formats: &[&Format]) -> Vec<FormatOffer> {
    for first in 0..rows.len() {
        let alike: Vec<usize> = (first..rows.len())
            .filter(|at| rows[*at].looks_like(&rows[first]))
            .collect();
        if alike.len() < 2 {
            continue;
        }
        let named: Vec<usize> = alike
            .into_iter()
            .filter(|at| has_file_name(formats[*at]))
            .collect();
        let links: Vec<_> = named.iter().map(|at| &formats[*at].url).collect();
        let names = Rc::new(Names::of(&links));
        for (at, name) in named.into_iter().zip(names.whole()) {
            rows[at].format = name.clone();
            rows[at].names = Some(names.clone());
        }
    }
    rows
}

/// The languages of the sounds, each once, in the site's order.
fn sounds(info: &MediaInfo) -> Vec<SoundOffer> {
    let mut sounds: Vec<SoundOffer> = Vec::new();
    for format in info.formats.iter().filter(|format| format.kind.has_audio()) {
        let Some(lang) = &format.language else {
            continue;
        };
        let original = format
            .note
            .as_ref()
            .is_some_and(|note| note.to_lowercase().contains("original"));
        match sounds.iter_mut().find(|sound| sound.lang == *lang) {
            Some(sound) => sound.original |= original,
            None => sounds.push(SoundOffer {
                lang: lang.clone(),
                original,
            }),
        }
    }
    sounds
}

/// The subtitles, each language once although it comes in several file types.
fn subtitles(info: &MediaInfo) -> Vec<SubtitleOffer> {
    let mut offers = Vec::new();
    for subtitle in &info.subtitles {
        let offer = SubtitleOffer {
            lang: subtitle.lang.clone(),
            automatic: subtitle.auto_generated,
        };
        if !offers.contains(&offer) {
            offers.push(offer);
        }
    }
    offers
}

/// The uploader when all the videos have the same one.
fn common_uploader<'a>(
    mut infos: impl Iterator<Item = Option<&'a MediaInfo>>,
) -> Option<SharedString> {
    let name = |info: Option<&'a MediaInfo>| Some(info?.uploader.as_ref()?.name.as_str());
    let first = name(infos.next()?)?;
    infos
        .all(|info| name(info) == Some(first))
        .then(|| one_line(first))
        .flatten()
}

/// The title, or the link when the page gives none.
fn title(info: &MediaInfo) -> SharedString {
    one_line(&info.title).unwrap_or_else(|| short_link(&info.webpage_url))
}

/// A link that stands for a title.
fn short_link(link: &Url) -> SharedString {
    format::middle(links::bare(link).trim_end_matches('/')).into()
}

fn duration(info: &MediaInfo) -> Option<Duration> {
    info.duration_ms
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

fn host(link: &str) -> Option<SharedString> {
    format::host(link).map(Into::into)
}

/// A name from a page without its line breaks, if anything is left of it.
pub(crate) fn one_line(text: &str) -> Option<SharedString> {
    let words: Vec<&str> = text.split_whitespace().collect();
    (!words.is_empty()).then(|| words.join(" ").into())
}

#[cfg(test)]
mod tests {
    use allmedia_core::{Author, Protocol, Subtitle};

    use super::*;

    const MB: u64 = 1024 * 1024;

    fn url(link: &str) -> Url {
        Url::parse(link).unwrap()
    }

    fn format(id: &str, kind: FormatKind) -> Format {
        let mut format: Format = serde_format(id);
        format.kind = kind;
        if kind == FormatKind::AudioOnly {
            (format.width, format.height, format.vcodec) = (None, None, None);
            format.ext = "m4a".into();
        }
        if kind == FormatKind::VideoOnly {
            format.acodec = None;
        }
        format
    }

    fn serde_format(id: &str) -> Format {
        Format {
            id: id.into(),
            kind: FormatKind::Muxed,
            protocol: allmedia_core::Protocol::Http,
            url: url("https://cdn.example.com/v.mp4"),
            track: None,
            ext: "mp4".into(),
            vcodec: Some("avc1.640028".into()),
            acodec: Some("mp4a.40.2".into()),
            width: Some(1920),
            height: Some(1080),
            fps: None,
            tbr_kbps: None,
            filesize: None,
            language: None,
            note: None,
            http_headers: Default::default(),
        }
    }

    fn media(formats: Vec<Format>) -> MediaInfo {
        MediaInfo {
            extractor: "example".into(),
            id: "1".into(),
            title: "A title\nin two lines".into(),
            webpage_url: url("https://www.example.com/watch/1"),
            uploader: Some(Author {
                name: "Ama".into(),
                id: None,
                url: None,
            }),
            description: None,
            timestamp: None,
            duration_ms: Some(768_000),
            thumbnails: Vec::new(),
            formats,
            subtitles: Vec::new(),
            http_headers: Default::default(),
            drm: false,
            is_live: false,
            left_out: vec![],
        }
    }

    fn take(ids: &[&str]) -> Take {
        Take::Formats {
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            container: None,
        }
    }

    /// The offer when every preset takes the first format and nothing is out
    /// of reach.
    fn offer(info: &MediaInfo) -> Offer {
        Offer::from_media(info, &first_format())
    }

    fn first_format() -> Answers<'static> {
        Answers {
            presets: &[Preset::Best, Preset::Audio],
            takes: &|info, _| match info.formats.first() {
                Some(format) => take(&[&format.id]),
                None => Take::Nothing(Reason::not_offered()),
            },
            reason: &|_| None,
        }
    }

    fn only_row(format: Format) -> FormatOffer {
        let offer = offer(&media(vec![format]));
        offer.formats()[0].clone()
    }

    #[test]
    fn a_size_is_exact_estimated_or_unknown() {
        let mut exact = format("a", FormatKind::Muxed);
        exact.filesize = Some(142 * MB);
        exact.tbr_kbps = Some(1);
        assert_eq!(only_row(exact.clone()).size, Size::Exact(142 * MB));

        let mut about = exact.clone();
        // A zero says nothing.
        about.filesize = Some(0);
        about.tbr_kbps = Some(1000);
        assert_eq!(only_row(about.clone()).size, Size::About(96_000_000));

        about.tbr_kbps = None;
        assert_eq!(only_row(about.clone()).size, Size::Unknown);
        about.tbr_kbps = Some(1000);
        let mut endless = media(vec![about]);
        endless.duration_ms = None;
        assert_eq!(offer(&endless).formats()[0].size, Size::Unknown);
    }

    #[test]
    fn a_sum_is_as_uncertain_as_its_parts() {
        let (exact, about) = (Size::Exact(2), Size::About(3));
        assert_eq!(exact.plus(exact), Size::Exact(4));
        assert_eq!(exact.plus(about), Size::About(5));
        assert_eq!(about.plus(exact), Size::About(5));
        assert_eq!(about.plus(Size::Unknown), Size::Unknown);
        assert_eq!(Size::Unknown.plus(exact), Size::Unknown);
    }

    #[test]
    fn a_smooth_picture_says_its_frame_rate() {
        let quality = |fps| {
            let mut format = format("a", FormatKind::Muxed);
            format.fps = fps;
            only_row(format).quality.unwrap()
        };
        assert_eq!(quality(Some(60.)), "1080p60");
        assert_eq!(quality(Some(59.94)), "1080p60");
        assert_eq!(quality(Some(29.97)), "1080p");
        assert_eq!(quality(Some(f32::NAN)), "1080p");
        assert_eq!(quality(None), "1080p");
    }

    #[test]
    fn a_portrait_video_is_named_by_its_short_side() {
        let mut portrait = format("a", FormatKind::Muxed);
        (portrait.width, portrait.height) = (Some(1080), Some(1920));
        assert_eq!(only_row(portrait.clone()).quality.unwrap(), "1080p");
        portrait.width = None;
        assert_eq!(only_row(portrait.clone()).quality.unwrap(), "1920p");
        portrait.height = None;
        assert_eq!(only_row(portrait).quality, None);
    }

    #[test]
    fn a_picture_alone_and_a_sound_alone_say_so() {
        let video = only_row(format("v", FormatKind::VideoOnly));
        assert_eq!(video.kind, FormatKind::VideoOnly);
        assert_eq!(video.format, "MP4 · H.264");
        let sound = only_row(format("a", FormatKind::AudioOnly));
        assert_eq!(sound.kind, FormatKind::AudioOnly);
        assert_eq!(sound.quality, None);
        assert_eq!(sound.format, "M4A · AAC");
    }

    #[test]
    fn formats_nothing_is_told_of_are_known_by_their_files() {
        let bare = |name: &str| {
            let mut format = format(name, FormatKind::Muxed);
            format.url = url(&format!("https://cdn.example.com/talk/{name}?token=secret"));
            (format.width, format.height) = (None, None);
            (format.tbr_kbps, format.filesize) = (None, None);
            format
        };
        let shown = |formats: &[Format]| -> Vec<String> {
            let offer = offer(&media(formats.to_vec()));
            offer
                .formats()
                .iter()
                .map(|f| f.format.to_string())
                .collect()
        };
        const FACTS: &str = "MP4 · H.264 · AAC";
        let [low, high] = ["low.mp4", "high.mp4"].map(bare);
        assert_eq!(shown(&[low.clone(), high.clone()]), ["high.mp4", "low.mp4"]);
        assert_eq!(
            shown(std::slice::from_ref(&low)),
            [FACTS],
            "alone it needs no name"
        );

        // One word of the page is enough.
        let mut told = high;
        told.tbr_kbps = Some(800);
        assert_eq!(shown(&[told, low]), [FACTS, FACTS]);
        // The same file name in two folders.
        let folders = ["hd/talk.mp4", "sd/talk.mp4"].map(bare);
        assert_eq!(shown(&folders), ["sd/talk.mp4", "hd/talk.mp4"]);
        // And without a name there is nothing to go by.
        assert_eq!(shown(&["play", "watch"].map(bare)), [FACTS, FACTS]);
        let streams = ["a.m3u8", "b.m3u8"].map(|name| Format {
            protocol: Protocol::Hls,
            ..bare(name)
        });
        assert_eq!(shown(&streams), [FACTS, FACTS]);
    }

    #[test]
    fn a_file_is_known_by_all_of_its_name() {
        let named = |name: &str| {
            let mut format = format(name, FormatKind::Muxed);
            format.url = url(&format!("https://cdn.example.com/{name}"));
            (format.width, format.height) = (None, None);
            (format.tbr_kbps, format.filesize) = (None, None);
            format
        };
        let links = [
            "talk-part-one-1080p-final.mp4",
            "talk-part-two-1080p-final.mp4",
            "Talk%20one.mp4",
            "%C6%90y%C9%9B%20Bm%20360p.mp4",
        ];
        let offer = offer(&media(links.map(named).to_vec()));
        let names: Vec<&str> = offer.formats().iter().map(|f| f.format.as_ref()).collect();
        assert_eq!(
            names,
            ["Ɛyɛ Bm 360p.mp4", "Talk one.mp4", links[1], links[0]]
        );
    }

    #[test]
    fn two_tracks_of_one_manifest_stay_two_rows() {
        let track = |id: &str| {
            let mut format = format(id, FormatKind::VideoOnly);
            format.protocol = allmedia_core::Protocol::Dash;
            format.url = url("https://cdn.example.com/v.mpd");
            format.track = Some(id.to_owned());
            format
        };
        let offer = offer(&media(vec![track("v1"), track("v2")]));
        let ids: Vec<_> = offer.formats().iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["v2", "v1"], "the one the core takes stands first");
    }

    #[test]
    fn the_best_format_is_first_and_sounds_are_last() {
        let video = |id: &str, height, fps, kind| {
            let mut format = format(id, kind);
            (format.width, format.height) = (Some(height * 16 / 9), Some(height));
            format.fps = Some(fps);
            format
        };
        let mut low = format("low", FormatKind::AudioOnly);
        low.tbr_kbps = Some(48);
        let mut high = format("high", FormatKind::AudioOnly);
        high.tbr_kbps = Some(128);
        let offer = offer(&media(vec![
            low,
            video("360", 360, 30., FormatKind::Muxed),
            video("1080", 1080, 30., FormatKind::VideoOnly),
            high,
            video("1080 whole", 1080, 30., FormatKind::Muxed),
            video("1080p60", 1080, 60., FormatKind::VideoOnly),
        ]));
        let ids: Vec<_> = offer.formats().iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["1080p60", "1080 whole", "1080", "360", "high", "low"]);
    }

    #[test]
    fn a_preset_says_what_it_gives() {
        let mut picture = format("v", FormatKind::VideoOnly);
        picture.filesize = Some(100 * MB);
        let mut sound = format("a", FormatKind::AudioOnly);
        sound.tbr_kbps = Some(128);
        let info = media(vec![picture, sound]);
        let offer = Offer::from_media(
            &info,
            &Answers {
                presets: &[
                    Preset::Best,
                    Preset::UpTo(720),
                    Preset::Compatible,
                    Preset::Audio,
                ],
                takes: &|_, preset| match preset {
                    Preset::Best => Take::Formats {
                        ids: vec!["v".into(), "a".into()],
                        container: Some("mkv".into()),
                    },
                    // Not among the formats.
                    Preset::UpTo(_) => take(&["gone"]),
                    Preset::Compatible => Take::Nothing(Reason::NeedsFfmpeg),
                    Preset::Audio => take(&["a"]),
                },
                reason: &|_| None,
            },
        );
        let [best, lower, compatible, audio] = offer.presets.as_slice() else {
            panic!("four presets");
        };
        assert_eq!(best.facts, "1080p · MKV");
        // One half is a guess, so the whole is.
        assert_eq!(best.size, Size::About(100 * MB + 12_288_000));
        assert_eq!(lower.reason, Some(Reason::not_offered()));
        assert_eq!(compatible.reason, Some(Reason::NeedsFfmpeg));
        assert_eq!(audio.facts, "M4A · 128 kbps");
        assert_eq!(audio.reason, None);
    }

    #[test]
    fn a_preset_nobody_can_tell_of_makes_nothing_up() {
        let answers = Answers {
            takes: &|_, _| Take::Untold,
            ..first_format()
        };
        let info = media(vec![format("a", FormatKind::Muxed)]);
        for preset in Offer::from_media(&info, &answers).presets {
            assert!(preset.facts.is_empty());
            assert_eq!(preset.size, Size::Unknown);
            assert_eq!(preset.reason, None, "it can be chosen all the same");
        }
    }

    #[test]
    fn a_protected_video_offers_nothing() {
        let mut info = media(vec![format("a", FormatKind::Muxed)]);
        info.drm = true;
        let offer = offer(&info);
        let presets = offer.presets.iter().map(|preset| &preset.reason);
        let formats = offer.formats().iter().map(|format| &format.reason);
        for reason in presets.chain(formats) {
            assert_eq!(*reason, Some(Reason::Protected));
        }
    }

    #[test]
    fn the_names_are_of_one_line() {
        let offer = offer(&media(Vec::new()));
        assert_eq!(offer.title.unwrap(), "A title in two lines");
        assert_eq!(offer.uploader.unwrap(), "Ama");
        assert_eq!(offer.host.unwrap(), "example.com");
    }

    #[test]
    fn languages_are_offered_once() {
        let sound = |id: &str, lang: &str, note: Option<&str>| {
            let mut format = format(id, FormatKind::AudioOnly);
            format.language = Some(lang.into());
            format.note = note.map(Into::into);
            format
        };
        let mut info = media(vec![
            sound("1", "fr", None),
            sound("2", "en", None),
            sound("3", "en", Some("Original")),
        ]);
        let subtitle = |ext: &str, auto_generated| Subtitle {
            lang: "en".into(),
            url: url("https://example.com/s"),
            ext: ext.into(),
            auto_generated,
        };
        info.subtitles = vec![
            subtitle("vtt", false),
            subtitle("srt", false),
            subtitle("vtt", true),
        ];
        let Contents::One {
            sounds,
            subtitles,
            formats,
            ..
        } = offer(&info).contents
        else {
            panic!("one video");
        };
        let sounds: Vec<_> = sounds.iter().map(|s| (&*s.lang, s.original)).collect();
        assert_eq!(sounds, [("fr", false), ("en", true)]);
        let automatic: Vec<_> = subtitles.iter().map(|s| s.automatic).collect();
        assert_eq!(automatic, [false, true]);
        // With several languages the rows would look the same without them.
        assert!(formats.iter().any(|f| f.format == "M4A · AAC · French"));
    }

    fn playlist(entries: Vec<PlaylistEntry>) -> Playlist {
        Playlist {
            extractor: "example".into(),
            id: "p".into(),
            title: Some("A list".into()),
            webpage_url: url("https://example.com/list"),
            entries,
            left_out: vec![],
        }
    }

    #[test]
    fn a_playlist_becomes_a_list_of_videos() {
        let mut protected = media(vec![format("a", FormatKind::Muxed)]);
        protected.drm = true;
        let mut fine = media(vec![format("a", FormatKind::Muxed)]);
        fine.formats[0].filesize = Some(MB);
        let entries = vec![
            PlaylistEntry::Media(Box::new(fine)),
            PlaylistEntry::Media(Box::new(protected)),
            PlaylistEntry::Media(Box::new(media(Vec::new()))),
        ];
        let found = Inspection::Playlist(playlist(entries.clone()));
        let offer = Offer::from_inspection(&found, &first_format()).unwrap();
        assert_eq!(offer.title, Some("A list".into()));
        assert_eq!(offer.uploader, Some("Ama".into()));
        let [fine, protected, empty] = offer.videos() else {
            panic!("three videos");
        };
        let fit = Fit {
            size: Size::Exact(MB),
            reason: None,
        };
        assert_eq!(fine.fits, [fit.clone(), fit]);
        assert_eq!(fine.reason, None);
        assert_eq!(protected.reason, Some(Reason::Protected));
        assert!(matches!(empty.reason, Some(Reason::Other(_))));

        // A link that was not read has no uploader, so there is no common one.
        let mut entries = entries;
        entries.push(PlaylistEntry::link(url("https://www.example.com/watch/2")));
        let offer = Offer::from_playlist(&playlist(entries), &first_format());
        assert_eq!(offer.uploader, None);
        assert_eq!(offer.videos()[3].title, "example.com/…/2");
    }

    #[test]
    fn a_link_that_stands_for_a_title_keeps_its_secrets() {
        for (link, title) in [
            (
                "https://bob:hunter2@cdn.example/f/one.mp4?token=hunter2",
                "cdn.example/…/one.mp4",
            ),
            (
                "https://bob:hunter2@cdn.example/one.mp4#hunter2",
                "cdn.example/one.mp4",
            ),
            (
                "https://onedrive.live.com/?cid=A1&id=A1%2142&authkey=hunter2",
                "onedrive.live.com",
            ),
            // Not every `:` and `@` is a part of a login.
            (
                "https://media.example:8443/@ann/one.mp4?token=hunter2",
                "media.example:8443/…/one.mp4",
            ),
        ] {
            let mut page = media(Vec::new());
            (page.title, page.webpage_url) = (String::new(), url(link));
            let offer = Offer::from_media(&page, &first_format());
            assert_eq!(offer.title.unwrap(), title);
            // An item of a list has a shorter title, and the rest of it in
            // the tooltip.
            let entry = PlaylistEntry::link(url(link));
            let offer = Offer::from_playlist(&playlist(vec![entry]), &first_format());
            let [item] = offer.videos() else {
                panic!("one item");
            };
            let whole = item.link.as_ref().unwrap();
            assert!(title.ends_with(item.title.as_ref()), "{}", item.title);
            assert!(!whole.contains("hunter2"), "{whole}");
        }
    }

    /// A file of a shared folder has a link that says nothing to anyone.
    #[test]
    fn an_item_has_the_name_that_its_list_gives_it() {
        const OF_LINK: &str = "drive.example/…/1SampleSample";
        let link = "https://drive.example/file/d/1SampleSample/view";
        for (name, title) in [
            (Some("Holiday\n plan.pdf"), "Holiday plan.pdf"),
            (Some(" \n"), OF_LINK),
            (None, OF_LINK),
        ] {
            let entry = PlaylistEntry::titled(url(link), name.map(Into::into));
            let offer = Offer::from_playlist(&playlist(vec![entry]), &first_format());
            let [item] = offer.videos() else {
                panic!("one item");
            };
            assert_eq!(item.title.as_ref(), title);
            // The tooltip still says where it is.
            let whole = item.link.as_ref().unwrap();
            assert_eq!(whole.as_ref(), "drive.example/file/d/1SampleSample/view");
        }
    }

    #[test]
    fn a_video_is_out_of_reach_when_each_of_its_formats_is() {
        let info = media(vec![
            format("a", FormatKind::VideoOnly),
            format("b", FormatKind::Muxed),
        ]);
        let reason_with = |reason: &dyn Fn(&Format) -> Option<Reason>| {
            let answers = Answers {
                reason,
                ..first_format()
            };
            let list = playlist(vec![PlaylistEntry::Media(Box::new(info.clone()))]);
            let of_list = Offer::from_playlist(&list, &answers).videos()[0].clone();
            of_list.reason
        };
        let silent = |f: &Format| (f.id == "a").then_some(Reason::NeedsFfmpeg);
        assert_eq!(reason_with(&silent), None);
        assert_eq!(
            reason_with(&|_| Some(Reason::NeedsFfmpeg)),
            Some(Reason::NeedsFfmpeg)
        );
    }

    #[test]
    fn a_batch_names_its_sites() {
        let at = |link: &str| {
            let mut info = media(Vec::new());
            info.webpage_url = url(link);
            info
        };
        let infos = [
            at("https://youtube.com/1"),
            at("https://x.com/2"),
            at("https://www.youtube.com/3"),
            at("https://vimeo.com/4"),
        ];
        let mut offer = batch(&infos);
        assert_eq!(offer.host.clone().unwrap(), "from 3 sites");
        offer.keep(&[0, 2, 1]);
        assert_eq!(offer.host.clone().unwrap(), "youtube.com, x.com");
        offer.keep(&[1]);
        assert_eq!(offer.host.clone().unwrap(), "x.com");
        // A list is of the site it is on, whatever is left of it.
        let entries = vec![PlaylistEntry::Media(Box::new(infos[1].clone()))];
        let mut offer = Offer::from_playlist(&playlist(entries), &first_format());
        offer.keep(&[0]);
        assert_eq!(offer.host.clone().unwrap(), "example.com");
    }

    fn batch(infos: &[MediaInfo]) -> Offer {
        let links: Vec<Offer> = infos.iter().map(offer).collect();
        let keyed = links.iter().enumerate();
        Offer::from_batch(keyed.map(|(at, link)| (at.to_string(), link)))
    }

    #[test]
    fn a_batch_is_what_its_links_offer() {
        let mut large = media(vec![format("a", FormatKind::Muxed)]);
        large.formats[0].filesize = Some(200 * MB);
        large.title = "Large".into();
        let small = media(vec![format("b", FormatKind::Muxed)]);
        let mut links = [large, small].map(|info| offer(&info));
        // The second one has no sound of its own.
        links[1].presets[1].reason = Some(Reason::not_offered());
        let keyed = ["one", "two"].map(str::to_owned).into_iter().zip(&links);
        let offer = Offer::from_batch(keyed);
        assert_eq!(offer.title, None);
        let presets: Vec<_> = offer.presets.iter().map(|p| p.preset).collect();
        assert_eq!(presets, [Preset::Best, Preset::Audio]);
        assert!(offer.presets.iter().all(|preset| preset.reason.is_none()));
        let [large, small] = offer.videos() else {
            panic!("two videos");
        };
        assert_eq!((large.item, small.item), (Some(0), Some(1)));
        assert_eq!((&*large.key, large.title.as_ref()), ("one", "Large"));
        assert_eq!(large.duration, Some(Duration::from_secs(768)));
        assert_eq!(large.fits[0].size, Size::Exact(200 * MB));
        assert_eq!(small.reason, None, "there is still its picture");
        assert_eq!(small.why_not(Some(0)), None);
        assert_eq!(small.why_not(Some(1)), Some(&Reason::not_offered()));
        assert_eq!(small.why_not(None), None);
    }

    #[test]
    fn what_the_page_of_one_link_has_besides_stands_at_its_video() {
        let mut trailer = media(vec![format("a", FormatKind::Muxed)]);
        let film = LeftOut::new("/film", 0, LeftOutReason::Protected, "");
        trailer.left_out = vec![film];
        let other = media(vec![format("b", FormatKind::Muxed)]);
        let missing = Some("1 video is DRM-protected and can’t be downloaded".into());
        let said = |offer: &Offer| {
            assert_eq!(offer.left_out, None);
            let videos = offer.videos().iter();
            videos.map(|it| it.left_out.clone()).collect::<Vec<_>>()
        };
        let infos = [trailer, other];
        assert_eq!(said(&batch(&infos)), [missing.clone(), None]);
        let entries = infos.map(|info| PlaylistEntry::Media(Box::new(info)));
        let list = Offer::from_playlist(&playlist(entries.into()), &first_format());
        assert_eq!(said(&list), [missing, None]);
    }

    #[test]
    fn a_preset_that_none_of_the_videos_has_is_out_of_reach() {
        let whys = |whys: &[Option<Reason>]| {
            let links: Vec<Offer> = whys
                .iter()
                .map(|why| {
                    let mut link = offer(&media(vec![format("a", FormatKind::Muxed)]));
                    link.presets[1].reason = why.clone();
                    link
                })
                .collect();
            let offer = Offer::from_batch(links.iter().map(|link| (String::new(), link)));
            assert_eq!(offer.presets[0].reason, None);
            offer.presets[1].reason.clone()
        };
        let (not_offered, ffmpeg) = (Some(Reason::not_offered()), Some(Reason::NeedsFfmpeg));
        assert_eq!(whys(&[not_offered.clone(), None]), None);
        assert_eq!(whys(&[ffmpeg.clone(), ffmpeg.clone()]), ffmpeg);
        assert_eq!(
            whys(&[not_offered.clone(), not_offered.clone()]),
            Some(Reason::Other("Not offered for these videos".into()))
        );
        assert_eq!(whys(&[not_offered, ffmpeg]), Some(Reason::cannot()));
    }

    #[test]
    fn what_a_list_could_not_hold_stands_in_its_place() {
        let entry = |id: &str| {
            let mut info = media(vec![format(id, FormatKind::Muxed)]);
            info.title = id.into();
            PlaylistEntry::Media(Box::new(info))
        };
        let mut list = playlist(vec![entry("a"), entry("b")]);
        let gone = |index, reason| LeftOut::new(format!("{index}"), index, reason, "gone");
        list.left_out = vec![
            gone(0, LeftOutReason::Protected),
            gone(2, LeftOutReason::ServerError),
            // Further down than there is anything.
            gone(9, LeftOutReason::Refused),
            gone(5, LeftOutReason::Gone),
        ];
        let offer = Offer::from_playlist(&list, &first_format());
        let rows: Vec<_> = offer
            .videos()
            .iter()
            .map(|video| (video.item, video.title.as_ref(), video.reason.clone()))
            .collect();
        let other = |text: &'static str| Some(Reason::Other(text.into()));
        const UNKNOWN: &str = "Title unknown";
        assert_eq!(
            rows,
            [
                (None, UNKNOWN, Some(Reason::Protected)),
                (Some(0), "a", None),
                (None, UNKNOWN, other("Can’t be reached now")),
                (Some(1), "b", None),
                (None, UNKNOWN, other("Not there any more")),
                (None, UNKNOWN, other("Refused by the site")),
            ]
        );
    }
}
