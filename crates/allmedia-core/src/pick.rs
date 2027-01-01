//! The choice of what to download from the formats a page offers.

use std::{cell::RefCell, collections::HashMap};

use allmedia_extract::{
    ExtractError, Selection, Selector,
    types::{Format, FormatKind, MediaInfo, Protocol},
};
use allmedia_media::{AudioCodec, Container};
use allmedia_net::Url;
use allmedia_stream::{StreamError, dash::DashManifest};

use crate::{
    CoreError, Failure, FailureKind, FormatOffer, FormatPick,
    tools::{Kit, PartShape},
};

/// What the playlist of a stream told about the pieces of a format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pieces {
    /// They are in this container; `None` when only the pieces themselves
    /// can tell.
    In(Option<Container>),
    /// They can't be had, for a reason that stays: the stream is protected,
    /// or it is of a kind that isn't supported.
    No(Failure),
}

/// The playlists that have been read for one media: those of its HLS formats,
/// and its DASH manifests, each of which tells about many formats.
#[derive(Debug, Clone, Default)]
pub(crate) struct Playlists {
    read: Vec<Playlist>,
    /// The formats whose playlist can't be read for now, by their ids, and
    /// why. They can't be had until the next look, but nothing else is taken
    /// in their place: that would be for good.
    out_of_reach: Vec<(String, Failure)>,
    /// The formats whose own playlist failed at an earlier look, by their
    /// ids. At the next one the others come first.
    failed_before: Vec<String>,
    manifests: Vec<(Url, DashManifest)>,
}

#[derive(Debug, Clone)]
struct Playlist {
    id: String,
    protocol: Protocol,
    has_video: bool,
    pieces: Pieces,
}

/// After this many HLS playlists that tell the same, another one is taken to be
/// like them if that means that it can be had. And after this many failures a
/// server is left alone.
pub(crate) const ENOUGH: usize = 3;

impl Playlists {
    pub(crate) fn add(&mut self, format: &Format, pieces: Pieces) {
        self.read.push(Playlist {
            id: format.id.clone(),
            protocol: format.protocol,
            has_video: format.kind.has_video(),
            pieces,
        });
    }

    /// Keeps the manifest at `url`, so that its tracks can be fetched without
    /// asking for it again.
    pub(crate) fn keep(&mut self, url: Url, manifest: DashManifest) {
        self.manifests.push((url, manifest));
    }

    /// The manifest at `url`, if it was kept.
    pub(crate) fn manifest(&self, url: &Url) -> Option<&DashManifest> {
        let mut kept = self.manifests.iter().rev();
        kept.find(|(at, _)| at == url).map(|(_, read)| read)
    }

    /// Lets go of the manifests themselves, which can be large. What they
    /// told stays.
    pub(crate) fn drop_manifests(&mut self) {
        self.manifests.clear();
    }

    /// Whether this format is a stream whose playlist has not been read.
    pub(crate) fn lack(&self, format: &Format) -> bool {
        format.protocol != Protocol::Http
            && !self.read.iter().any(|read| read.id == format.id)
            && self.why_out_of_reach(format).is_none()
    }

    /// Notes that the playlist of `format` can't be read for now.
    pub(crate) fn put_out_of_reach(&mut self, format: &Format, why: Failure) {
        self.out_of_reach.push((format.id.clone(), why));
    }

    /// Notes that it was the playlist of `format` itself that failed, or the
    /// manifest it is in, and not that of another on its server.
    pub(crate) fn note_failure(&mut self, format: &Format) {
        if !self.has_failed(format) {
            self.failed_before.push(format.id.clone());
        }
    }

    /// Whether its own playlist has failed at this look or an earlier one.
    pub(crate) fn has_failed(&self, format: &Format) -> bool {
        self.failed_before.contains(&format.id)
    }

    /// Forgets what could not be read, so that it is tried again.
    pub(crate) fn reach_again(&mut self) {
        self.out_of_reach.clear();
    }

    pub(crate) fn why_out_of_reach(&self, format: &Format) -> Option<&Failure> {
        let mut noted = self.out_of_reach.iter();
        noted.find(|(id, _)| *id == format.id).map(|(_, why)| why)
    }

    /// `format` as a part of a download, by what is known about it.
    pub(crate) fn shape(&self, format: &Format) -> PartShape {
        match self.told(format) {
            Some(Pieces::In(container)) => PartShape::of(format, *container),
            _ => PartShape::of(format, None),
        }
    }

    /// What the playlist of `format` told about its pieces, if it has been
    /// read.
    fn told(&self, format: &Format) -> Option<&Pieces> {
        let mut read = self.read.iter();
        read.find(|read| read.id == format.id)
            .map(|read| &read.pieces)
    }

    /// The container that the pieces of `format` are taken to be in as long
    /// as its own playlist has not been read. The HLS playlists of one media
    /// are nearly always made by the same program, so when a few of them tell
    /// the same, a site is not asked for dozens.
    ///
    /// This is a guess, and good for a yes only: no format is refused, or
    /// passed over, for what others are ([`Offered::unsure`]). A manifest
    /// tells about all of its own formats, and nothing about another one.
    fn guess(&self, format: &Format) -> Option<Option<Container>> {
        if format.protocol != Protocol::Hls {
            return None;
        }
        let has_video = format.kind.has_video();
        let mut alike = (self.read.iter())
            .filter(|read| read.protocol == Protocol::Hls && read.has_video == has_video);
        let Pieces::In(container) = &alike.next()?.pieces else {
            return None;
        };
        let mut count = 1;
        for read in alike {
            if read.pieces != Pieces::In(*container) {
                return None;
            }
            count += 1;
        }
        (count >= ENOUGH).then_some(*container)
    }
}

/// What a download takes: one format, or a picture and its sound.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pick<'a> {
    /// First the picture, then the sound.
    pub(crate) formats: Vec<&'a Format>,
    /// The container in which these become one file. `None`: a file that is
    /// saved as it is.
    pub(crate) container: Option<Container>,
}

impl Pick<'_> {
    /// What is kept and shown of it.
    pub(crate) fn summary(&self) -> FormatPick {
        FormatPick {
            ids: self.formats.iter().map(|f| f.id.clone()).collect(),
            label: self.label(),
        }
    }

    /// In a few words: `1080p mp4`, `audio m4a`. The number is the frame's
    /// short side, which is what people call a video's quality whichever way
    /// up it is.
    fn label(&self) -> String {
        let Some(format) = self.formats.first() else {
            return String::new();
        };
        let ext = match self.container {
            Some(container) => container.extension(),
            None => format.ext.trim(),
        };
        if format.kind == FormatKind::AudioOnly {
            return format!("audio {ext}").trim_end().to_owned();
        }
        let short_side = match (format.width, format.height) {
            (Some(w), Some(h)) => Some(w.min(h)),
            (_, h) => h,
        };
        let mut label = match short_side {
            Some(p) => format!("{p}p {ext}").trim_end().to_owned(),
            None if ext.is_empty() => "video".to_owned(),
            None => ext.to_owned(),
        };
        if format.kind == FormatKind::VideoOnly && self.formats.len() == 1 {
            label.push_str(", no sound");
        }
        label
    }
}

/// The formats of one media, and what the backends of `kit` can do with
/// them.
pub(crate) struct Offered<'a, 'k> {
    info: &'a MediaInfo,
    kit: &'k Kit,
    playlists: &'k Playlists,
    /// What the backends said, because a page can offer hundreds of pairs
    /// and a handful of kinds of them.
    asked: RefCell<HashMap<Vec<PartShape>, Result<Container, Failure>>>,
}

impl<'a, 'k> Offered<'a, 'k> {
    pub(crate) fn new(info: &'a MediaInfo, kit: &'k Kit, playlists: &'k Playlists) -> Self {
        Self {
            info,
            kit,
            playlists,
            asked: RefCell::default(),
        }
    }

    /// Whether there is anything to choose from: `Err` is why no format can
    /// be downloaded, whichever was chosen.
    pub(crate) fn can_choose(&self) -> Result<(), Failure> {
        if self.info.drm {
            return Err(ExtractError::Drm.into());
        }
        let mut why = None;
        for format in &self.info.formats {
            match self.take(vec![format]) {
                Ok(_) => return Ok(()),
                // Another format may lack only ffmpeg, which can be helped.
                Err(e) if e.kind == FailureKind::NeedsFfmpeg => why = Some(e),
                Err(e) => why = why.or(Some(e)),
            }
        }
        Err(why.unwrap_or_else(|| ExtractError::NoMedia(self.info.webpage_url.clone()).into()))
    }

    /// The download of these formats, first the picture and then the sound,
    /// or why it cannot be had.
    fn take(&self, formats: Vec<&'a Format>) -> Result<Pick<'a>, Failure> {
        self.is_over(&formats)?;
        let pick = self.join(formats)?;
        self.is_in_reach(&pick.formats)?;
        Ok(pick)
    }

    /// Nothing can be had of a stream while it is live.
    fn is_over(&self, formats: &[&Format]) -> Result<(), Failure> {
        let has_stream = formats.iter().any(|f| f.protocol != Protocol::Http);
        if self.info.is_live && has_stream {
            return Err(StreamError::Live.into());
        }
        Ok(())
    }

    /// `Err` if the playlist of one of these could not be read just now.
    fn is_in_reach(&self, formats: &[&Format]) -> Result<(), Failure> {
        let mut whys = formats.iter().map(|f| self.playlists.why_out_of_reach(f));
        whys.find_map(Option::<&Failure>::cloned)
            .map_or(Ok(()), Err)
    }

    /// These formats as one download, if a backend can make it, whatever
    /// stands in the way at the moment.
    ///
    /// A file is always one. A stream, and a picture with its sound, need a
    /// media backend that makes one file of them. As long as the playlist of
    /// a stream has not been read, its pieces are taken to be what a backend
    /// can use, whatever others on the page are.
    fn join(&self, formats: Vec<&'a Format>) -> Result<Pick<'a>, Failure> {
        let mut shapes = Vec::with_capacity(formats.len());
        let mut hopeful = Vec::with_capacity(formats.len());
        for format in &formats {
            if is_whole_manifest(format) {
                return Err(whole_manifest());
            }
            let (known, hoped) = match self.playlists.told(format) {
                Some(Pieces::No(why)) => return Err(why.clone()),
                Some(Pieces::In(container)) => (*container, *container),
                None => (
                    self.playlists.guess(format).flatten(),
                    Some(hoped_for(format)),
                ),
            };
            shapes.push(PartShape::of(format, known));
            hopeful.push(PartShape::of(format, hoped));
        }
        let container = match shapes.as_slice() {
            [one] if !one.is_stream => None,
            _ => Some(self.ask(shapes).or_else(|why| {
                let hoped = self.ask(hopeful);
                // The one that can be helped is told.
                hoped.map_err(|e| match e.kind {
                    FailureKind::NeedsFfmpeg => e,
                    _ => why,
                })
            })?),
        };
        Ok(Pick { formats, container })
    }

    /// A stream that `pick` takes only in the hope that its pieces can be
    /// used: its playlist has not been read, and what others told is not
    /// enough to say so.
    pub(crate) fn unsure(&self, pick: &FormatPick) -> Option<&'a Format> {
        let formats = self.by_ids(&pick.ids)?;
        let unread = |f: &&&Format| self.playlists.lack(f);
        let first = formats.iter().find(unread)?;
        let mut shapes = Vec::with_capacity(formats.len());
        for format in &formats {
            let container = match self.playlists.told(format) {
                Some(Pieces::In(container)) => *container,
                Some(Pieces::No(_)) => None,
                None if format.protocol == Protocol::Http => None,
                None => match self.playlists.guess(format) {
                    Some(container) => container,
                    None if self.playlists.lack(format) => return Some(format),
                    None => None,
                },
            };
            shapes.push(PartShape::of(format, container));
        }
        self.ask(shapes).is_err().then_some(*first)
    }

    /// The container that these become one file in, or why there is none.
    fn ask(&self, mut shapes: Vec<PartShape>) -> Result<Container, Failure> {
        for stream in shapes.iter_mut().flat_map(|shape| &mut shape.streams) {
            stream.language = None;
        }
        let answer = |shapes: &Vec<PartShape>| {
            let container = self.kit.container_for(shapes);
            container.map_err(|_| self.kit.why_not(shapes))
        };
        let mut asked = self.asked.borrow_mut();
        asked.entry(shapes).or_insert_with_key(answer).clone()
    }

    /// The formats with these ids, as the page offers them now, the picture
    /// first. `None` if one is missing.
    fn by_ids(&self, ids: &[String]) -> Option<Vec<&'a Format>> {
        let find = |id: &String| self.info.formats.iter().find(|f| f.id == *id);
        let mut formats: Vec<&Format> = ids.iter().map(find).collect::<Option<_>>()?;
        formats.sort_by_key(|f| !f.kind.has_video());
        Some(formats)
    }

    /// The formats an earlier run chose, taken again.
    pub(crate) fn same(&self, remembered: &FormatPick) -> Result<Pick<'a>, Failure> {
        if self.info.drm {
            return Err(ExtractError::Drm.into());
        }
        match self.by_ids(&remembered.ids) {
            Some(formats) if !formats.is_empty() => {
                if !is_one_download(&formats) {
                    return Err(Failure::new(FailureKind::Other, NOT_A_PAIR));
                }
                self.take(formats)
            }
            _ => Err(format_gone(remembered)),
        }
    }

    /// The formats a user picked by their ids.
    pub(crate) fn chosen(&self, ids: Vec<String>) -> Result<FormatPick, CoreError> {
        let picked = ids_alone(ids)?;
        let known = |id: &String| self.info.formats.iter().any(|f| f.id == *id);
        if let Some(id) = picked.ids.iter().find(|id| !known(id)) {
            let unknown = format!("this download has no format {id:?}");
            return Err(CoreError::InvalidFormat(unknown));
        }
        if self
            .by_ids(&picked.ids)
            .is_some_and(|formats| !is_one_download(&formats))
        {
            return Err(CoreError::InvalidFormat(NOT_A_PAIR.into()));
        }
        self.same(&picked)
            .map(|pick| pick.summary())
            .map_err(CoreError::Failed)
    }

    /// What there is to say about one of the formats before it is chosen.
    /// [`Offered::chosen`] says the same of these ids.
    pub(crate) fn offer(&self, format: &Format) -> FormatOffer {
        let of = |ids: Vec<String>| {
            let label = String::new();
            self.same(&FormatPick { ids, label })
                .map(|pick| pick.summary())
        };
        let with = |sound| of(vec![format.id.clone(), sound]);
        FormatOffer {
            alone: of(vec![format.id.clone()]),
            with_sound: self.sound_for(format).map(|sound| sound.and_then(with)),
        }
    }

    /// The best sound that `video` can be joined with, by its id, or why
    /// there is none that goes with it. `None` for a format that is no silent
    /// video, or if the media has no sound on its own.
    fn sound_for(&self, video: &Format) -> Option<Result<String, Failure>> {
        if video.kind != FormatKind::VideoOnly {
            return None;
        }
        let best = Selector::parse("ba").ok()?;
        let mut left: Vec<Format> = (self.info.formats.iter())
            .filter(|f| f.kind == FormatKind::AudioOnly)
            .cloned()
            .collect();
        let mut why = None;
        while let Some(ids) = selected(&best, &left, self.info.duration_ms) {
            let sound = ids.first()?;
            match self.join(self.by_ids(&[video.id.clone(), sound.clone()])?) {
                Ok(_) => return Some(Ok(sound.clone())),
                Err(no) => {
                    why.get_or_insert(no);
                }
            }
            left.retain(|f| f.id != *sound);
        }
        why.map(Err)
    }

    /// What `selector` downloads. The job path and [`crate::CoreHandle::inspect`]
    /// both choose here, so what a UI shows before a download is what the
    /// download takes.
    ///
    /// The choice is made among what can be downloaded, by these rules:
    ///
    /// - Files, HLS streams and the tracks of a DASH manifest count alike,
    ///   alone or as a picture with its sound, and the two of a pair may come
    ///   in different ways. A DASH manifest that nobody has taken apart into
    ///   its tracks does not count.
    /// - The selector is asked first, about everything that is left. If no
    ///   media backend can make one file of what it takes, it is asked again
    ///   without that. So a VP9 picture with Opus sound gives way to the
    ///   best H.264 with AAC where there is no ffmpeg, and that to the best
    ///   single file. The selector's limits (a resolution, a container)
    ///   count each time.
    /// - A media with no sound anywhere (a GIF post, a silent clip) is whole
    ///   in each of its videos, so a selector that asks for one with sound
    ///   gets the video it would have picked.
    /// - A media with no picture anywhere (a song, a podcast) is whole in each
    ///   of its sounds in the same way.
    /// - A sound-only format is not taken in place of a video that exists
    ///   but cannot be had. A selector that asks for sound alone still gets
    ///   it.
    /// - A silent video is not taken in place of one whose sound exists but
    ///   cannot be had. A selector that asks for the picture alone (`bv`)
    ///   still gets it.
    /// - When nothing is left, the failure is why the first choice could not
    ///   be had, or [`FailureKind::NeedsFfmpeg`] where that would get one.
    /// - What can't be had only for now, a live stream or one whose server
    ///   doesn't answer, is a failure. Another format would be for good.
    pub(crate) fn pick(&self, selector: &Selector) -> Result<Pick<'a>, Failure> {
        match self.can_choose() {
            // Of those that the selector asks for, that is told below.
            Err(e) if e.kind != FailureKind::NeedsFfmpeg => return Err(e),
            _ => {}
        }
        let offered = &self.info.formats;
        let duration = self.info.duration_ms;
        let has_sound = offered.iter().any(|f| f.kind.has_audio());
        let has_video = offered.iter().any(|f| f.kind.has_video());
        // What the media is whole in, if there is nothing else.
        let alone = if has_video {
            FormatKind::VideoOnly
        } else {
            FormatKind::AudioOnly
        };

        let mut left: Vec<Format> = offered
            .iter()
            .filter(|f| !is_whole_manifest(f))
            .cloned()
            .collect();
        let mut why: Option<Failure> = None;
        let pick = loop {
            let mut ids = selected(selector, &left, duration);
            if ids.is_none() && !(has_sound && has_video) {
                ids = selected(selector, &as_whole_files(&left, alone), duration);
            }
            let Some(formats) = ids.and_then(|ids| self.by_ids(&ids)) else {
                break None;
            };
            match self.join(formats.clone()) {
                Ok(pick) => break Some(pick),
                Err(no) => {
                    // The first, or one that can be helped.
                    let can_be_helped = |e: &Failure| e.kind == FailureKind::NeedsFfmpeg;
                    why = why.filter(|why| can_be_helped(why) || !can_be_helped(&no));
                    why.get_or_insert(no);
                    self.leave_out(&mut left, &formats);
                }
            }
        };

        // What the selector would take if everything could be had: with the
        // formats as they are, and with every video counted as whole.
        let as_is = selected(selector, offered, duration).and_then(|ids| self.by_ids(&ids));
        let as_whole = selected(selector, &as_whole_files(offered, alone), duration)
            .and_then(|ids| self.by_ids(&ids));
        let only = |wanted: &Option<Vec<&Format>>, kind| matches!(wanted.as_deref(), Some([f]) if f.kind == kind);
        let out_of_reach = || {
            why.clone().unwrap_or_else(|| {
                let ideal = as_is.iter().chain(&as_whole).flatten();
                if ideal.into_iter().any(|f| is_whole_manifest(f)) {
                    whole_manifest()
                } else {
                    Failure::new(FailureKind::Other, "the video and its sound are separate here, and the chosen quality asks for one file with both")
                }
            })
        };

        let Some(pick) = pick else {
            return Err(if as_is.is_some() || as_whole.is_some() {
                out_of_reach()
            } else {
                Failure::new(FailureKind::Other, "no format matches the chosen quality")
            });
        };
        if let [format] = pick.formats.as_slice() {
            let settled_for = match format.kind {
                FormatKind::AudioOnly => {
                    has_video
                        && !(only(&as_is, FormatKind::AudioOnly)
                            && only(&as_whole, FormatKind::AudioOnly))
                }
                FormatKind::VideoOnly => has_sound && !only(&as_is, FormatKind::VideoOnly),
                FormatKind::Muxed => false,
            };
            if settled_for {
                return Err(out_of_reach());
            }
        }
        self.is_over(&pick.formats)?;
        self.is_in_reach(&pick.formats)?;
        Ok(pick)
    }

    /// Takes from `left` what stands in the way of a download of `refused`:
    /// the format itself, or of a pair the picture if there is no sound that
    /// goes with it, else the sounds that do not.
    fn leave_out(&self, left: &mut Vec<Format>, refused: &[&Format]) {
        let [video, _sound] = refused else {
            left.retain(|f| refused.iter().all(|no| no.id != f.id));
            return;
        };
        let goes_with = |sound: &Format| {
            let ids = [video.id.clone(), sound.id.clone()];
            self.by_ids(&ids)
                .is_some_and(|formats| self.join(formats).is_ok())
        };
        let sounds = |f: &Format| f.kind == FormatKind::AudioOnly;
        if left.iter().any(|f| sounds(f) && goes_with(f)) {
            left.retain(|f| !sounds(f) || goes_with(f));
        } else {
            left.retain(|f| f.id != video.id);
        }
    }
}

const NOT_A_PAIR: &str = "two formats are joined only if one is a video without sound \
                          and the other is sound alone";

/// The choice of a user by ids, as far as it can be checked without knowing
/// what the page offers.
pub(crate) fn ids_alone(ids: Vec<String>) -> Result<FormatPick, CoreError> {
    let wrong = match ids.as_slice() {
        [] => "no format was chosen",
        [a, b] if a == b => NOT_A_PAIR,
        [_] | [_, _] => {
            return Ok(FormatPick {
                ids,
                label: String::new(),
            });
        }
        _ => "at most two formats can be chosen: a video and its sound",
    };
    Err(CoreError::InvalidFormat(wrong.into()))
}

/// One format, or a picture without sound and sound alone, in this order.
fn is_one_download(formats: &[&Format]) -> bool {
    match formats {
        [_] => true,
        [video, sound] => {
            video.kind == FormatKind::VideoOnly && sound.kind == FormatKind::AudioOnly
        }
        _ => false,
    }
}

/// A DASH manifest as a format, with no word about which of its tracks is
/// meant: the site's extractor did not take it apart, or could not read it.
pub(crate) fn is_whole_manifest(format: &Format) -> bool {
    format.protocol == Protocol::Dash && format.track.is_none()
}

/// The container a stream is taken to come in until its playlist has been
/// read. MP3 mostly has none.
///
/// It is a hope and good for a yes only, never a thing to go by once the
/// playlist is there. The extension of a DASH track is that of its pieces as
/// the extractor gives it, and that of the result after
/// [`Media`](crate::media::Media) has put it right. So a track of VP9 or Opus that
/// says `webm` may still come in MP4 pieces. Its manifest tells, and is read
/// before anything is offered or downloaded.
pub(crate) fn hoped_for(format: &Format) -> Container {
    let sound = format.acodec.as_deref().and_then(AudioCodec::parse);
    if !format.kind.has_video() && sound == Some(AudioCodec::Mp3) {
        return Container::Mp3;
    }
    if format.protocol == Protocol::Dash && format.ext.trim().eq_ignore_ascii_case("webm") {
        Container::WebM
    } else {
        Container::Mp4
    }
}

/// The ids of what `selector` takes.
fn selected(
    selector: &Selector,
    formats: &[Format],
    duration_ms: Option<u64>,
) -> Option<Vec<String>> {
    Some(match selector.select(formats, duration_ms)? {
        Selection::Single(format) => vec![format.id.clone()],
        Selection::Merge { video, audio } => vec![video.id.clone(), audio.id.clone()],
    })
}

/// `formats` with every one of `kind` counted as a file with picture and
/// sound.
fn as_whole_files(formats: &[Format], kind: FormatKind) -> Vec<Format> {
    let mut formats = formats.to_vec();
    for format in &mut formats {
        if format.kind == kind {
            format.kind = FormatKind::Muxed;
        }
    }
    formats
}

fn whole_manifest() -> Failure {
    Failure::new(
        FailureKind::NeedsStreams,
        "this media is only offered as a DASH stream whose qualities are not known, \
         so none of them can be chosen",
    )
}

/// A playlist of playlists that the site's extractor did not take apart.
pub(crate) fn unlisted_stream() -> Failure {
    Failure::new(
        FailureKind::NeedsStreams,
        "this stream only leads to other streams, and choosing one of them isn't supported yet",
    )
}

pub(crate) fn format_gone(remembered: &FormatPick) -> Failure {
    let label = remembered.label.trim();
    let which = if label.is_empty() {
        String::new()
    } else {
        format!(" ({label})")
    };
    Failure::new(
        FailureKind::FormatGone,
        format!("the format this download started with{which} is no longer offered"),
    )
}

/// The failure of a job that never got as far as a file, because what the
/// user chose for it cannot be had. Trying again asks for another choice.
pub(crate) fn choice_gone(why: Failure) -> Failure {
    let words = match why.kind {
        // Nothing has started with this format, whatever `why` says.
        FailureKind::FormatGone => "the format you chose is not offered here".to_owned(),
        _ => why.message,
    };
    Failure::new(why.kind, format!("{words}; try again to choose another")).with(why.facts)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_extract::{DEFAULT_SELECTOR, Preset, types::Headers};
    use allmedia_net::Url;

    use super::*;
    use crate::DEFAULT_FORMAT;

    fn format(id: &str, kind: FormatKind, protocol: Protocol, height: Option<u32>) -> Format {
        let audio = kind == FormatKind::AudioOnly;
        Format {
            id: id.into(),
            kind,
            protocol,
            url: Url::parse(&format!("https://cdn.example/{id}")).unwrap(),
            track: None,
            ext: if audio { "m4a" } else { "mp4" }.into(),
            vcodec: None,
            acodec: None,
            width: height.map(|h| h * 16 / 9),
            height,
            fps: None,
            tbr_kbps: None,
            filesize: None,
            language: None,
            note: None,
            http_headers: Headers::new(),
        }
    }

    fn file(id: &str, height: u32) -> Format {
        format(id, FormatKind::Muxed, Protocol::Http, Some(height))
    }

    fn video(id: &str, height: u32) -> Format {
        format(id, FormatKind::VideoOnly, Protocol::Http, Some(height))
    }

    fn sound(id: &str) -> Format {
        format(id, FormatKind::AudioOnly, Protocol::Http, None)
    }

    fn info(formats: Vec<Format>) -> MediaInfo {
        MediaInfo {
            extractor: "test".into(),
            id: "1".into(),
            title: "A clip".into(),
            webpage_url: Url::parse("https://site.example/watch/1").unwrap(),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: None,
            thumbnails: vec![],
            formats,
            subtitles: vec![],
            http_headers: Headers::new(),
            drm: false,
            is_live: false,
            left_out: vec![],
        }
    }

    fn codec(mut format: Format, ext: &str, codec: &str) -> Format {
        format.ext = ext.into();
        if format.kind == FormatKind::AudioOnly {
            format.acodec = Some(codec.into());
        } else {
            format.vcodec = Some(codec.into());
        }
        format
    }

    /// Nobody but ffmpeg copies it out of an MP4 file.
    const VP9: &str = "vp09.00.50.08";

    fn hls(id: &str, kind: FormatKind, height: Option<u32>) -> Format {
        format(id, kind, Protocol::Hls, height)
    }

    /// The ids picked, joined by `+`, or the kind of the failure.
    fn picked_with(
        info: &MediaInfo,
        selector: &str,
        ffmpeg: bool,
        playlists: &Playlists,
    ) -> Result<String, FailureKind> {
        let selector = Selector::parse(selector).unwrap();
        Offered::new(info, &Kit::of_test(ffmpeg), playlists)
            .pick(&selector)
            .map(|pick| pick.summary().ids.join("+"))
            .map_err(|e| e.kind)
    }

    /// Where there is no ffmpeg.
    fn picked(info: &MediaInfo, selector: &str) -> Result<String, FailureKind> {
        picked_with(info, selector, false, &Playlists::default())
    }

    fn why(info: &MediaInfo, selector: &str) -> Failure {
        Offered::new(info, &Kit::of_test(false), &Playlists::default())
            .pick(&Selector::parse(selector).unwrap())
            .unwrap_err()
    }

    #[test]
    fn the_default_joins_the_best_video_and_sound() {
        let page = info(vec![
            file("360", 360),
            file("720", 720),
            video("v1080", 1080),
            sound("a"),
        ]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "v1080+a");
        assert_eq!(picked(&page, "b[height<=360]").unwrap(), "360");
        assert_eq!(picked(&page, "b").unwrap(), "720");
        // Asked for by name, a part of the media is given as it is.
        assert_eq!(picked(&page, "bv").unwrap(), "v1080");
        assert_eq!(picked(&page, "ba").unwrap(), "a");
        assert_eq!(picked(&page, "ba/b").unwrap(), "a");
        // The best video has its sound already: nothing to join.
        let page = info(vec![file("1080", 1080), video("v720", 720), sound("a")]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "1080");
    }

    #[test]
    fn what_no_backend_can_join_gives_way_to_the_next_best() {
        // The first pair is one that only ffmpeg reads from MP4.
        let vp9 = || codec(video("vp9", 2160), "mp4", VP9);
        let h264 = || codec(video("h264", 1080), "mp4", "avc1.640028");
        let opus = || Format {
            tbr_kbps: Some(160),
            ..codec(sound("opus"), "m4a", "opus")
        };
        let aac = || Format {
            tbr_kbps: Some(128),
            ..codec(sound("aac"), "m4a", "mp4a.40.2")
        };
        let page = info(vec![file("360", 360), h264(), vp9(), aac(), opus()]);
        let none = Playlists::default();
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "h264+aac");
        assert_eq!(
            picked_with(&page, DEFAULT_FORMAT, true, &none).unwrap(),
            "vp9+opus"
        );
        // The selector's limits count each time.
        let at_most_720 = Preset::MaxHeight(720).selector();
        assert_eq!(picked(&page, &at_most_720).unwrap(), "360");

        // No pair at all: the best single file.
        let page = info(vec![file("360", 360), vp9(), opus()]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "360");

        // Nothing but what needs ffmpeg.
        let page = info(vec![vp9(), opus()]);
        for selector in [DEFAULT_FORMAT, DEFAULT_SELECTOR, "vp9+opus"] {
            let failure = why(&page, selector);
            assert_eq!(failure.kind, FailureKind::NeedsFfmpeg, "{selector}");
            assert!(failure.message.contains("ffmpeg"), "{}", failure.message);
        }
        // The parts by themselves are files like any other.
        assert_eq!(picked(&page, "bv").unwrap(), "vp9");
        assert_eq!(picked(&page, "ba").unwrap(), "opus");

        // WebM needs nobody.
        let vp9 = codec(video("vp9", 2160), "webm", "vp09.00.50.08");
        let opus = codec(sound("opus"), "webm", "opus");
        let page = info(vec![file("360", 360), h264(), vp9, opus]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "vp9+opus");
    }

    #[test]
    fn one_file_with_both_is_not_made_up_from_two() {
        let page = info(vec![video("v720", 720), video("v1080", 1080), sound("a")]);
        for selector in ["b", "b/ba", "b[height<=720]/ba"] {
            let failure = why(&page, selector);
            assert_eq!(failure.kind, FailureKind::Other, "{selector}");
            assert!(failure.message.contains("separate"), "{}", failure.message);
        }
        // Sound alone, asked for as such, is not a video arriving silent.
        assert_eq!(picked(&page, "ba").unwrap(), "a");
        assert_eq!(picked(&page, &Preset::Audio.selector()).unwrap(), "a");
    }

    #[test]
    fn a_media_without_any_sound_downloads_its_best_video() {
        let page = info(vec![video("v360", 360), video("v720", 720)]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "v720");
        assert_eq!(picked(&page, DEFAULT_SELECTOR).unwrap(), "v720");
        assert_eq!(picked(&page, "b[height<=360]").unwrap(), "v360");
        assert_eq!(picked(&page, "ba"), Err(FailureKind::Other));
    }

    /// The core's default and the preset "Best" are two texts, and one choice.
    #[test]
    fn the_best_is_the_same_by_either_name() {
        let vp9 = |id: &str, height| codec(video(id, height), "mp4", VP9);
        let opus = |id: &str| codec(sound(id), "m4a", "opus");
        let stream = |id: &str, height| hls(id, FormatKind::Muxed, Some(height));
        let silent = |id: &str, height| hls(id, FormatKind::VideoOnly, Some(height));
        let track = |id: &str, kind, height| Format {
            track: Some(id.into()),
            ..format(id, kind, Protocol::Dash, height)
        };
        let (bv, ba) = (FormatKind::VideoOnly, FormatKind::AudioOnly);
        let mut protected = info(vec![file("720", 720)]);
        protected.drm = true;

        // What is on the page, and what is taken of it without ffmpeg and
        // with it.
        let needs = Err(FailureKind::NeedsFfmpeg);
        for (what, page, without, with) in [
            (
                "one file",
                info(vec![file("360", 360), file("720", 720)]),
                Ok("720"),
                Ok("720"),
            ),
            (
                "a pair and a file",
                info(vec![file("360", 360), video("v", 1080), sound("a")]),
                Ok("v+a"),
                Ok("v+a"),
            ),
            (
                "a pair for ffmpeg and a file",
                info(vec![file("360", 360), vp9("v", 1080), opus("a")]),
                Ok("360"),
                Ok("v+a"),
            ),
            (
                "a pair for ffmpeg",
                info(vec![vp9("v", 1080), opus("a")]),
                needs,
                Ok("v+a"),
            ),
            (
                "no sound",
                info(vec![video("v360", 360), video("v720", 720)]),
                Ok("v720"),
                Ok("v720"),
            ),
            ("sound only", info(vec![sound("a")]), Ok("a"), Ok("a")),
            (
                "a stream",
                info(vec![stream("s360", 360), stream("s720", 720)]),
                Ok("s720"),
                Ok("s720"),
            ),
            (
                "a stream in two parts",
                info(vec![silent("sv", 720), hls("sa", ba, None)]),
                Ok("sv+sa"),
                Ok("sv+sa"),
            ),
            (
                "a stream without sound",
                info(vec![silent("sv", 720)]),
                Ok("sv"),
                Ok("sv"),
            ),
            (
                "a stream of sound",
                info(vec![hls("sa", ba, None)]),
                Ok("sa"),
                Ok("sa"),
            ),
            (
                "a manifest",
                info(vec![track("tv", bv, Some(720)), track("ta", ba, None)]),
                Ok("tv+ta"),
                Ok("tv+ta"),
            ),
            (
                "a manifest of sound",
                info(vec![track("ta", ba, None)]),
                Ok("ta"),
                Ok("ta"),
            ),
            (
                "a whole manifest",
                info(vec![whole("d")]),
                Err(FailureKind::NeedsStreams),
                Err(FailureKind::NeedsStreams),
            ),
            (
                "protected",
                protected,
                Err(FailureKind::Drm),
                Err(FailureKind::Drm),
            ),
            (
                "nothing",
                info(vec![]),
                Err(FailureKind::NoMedia),
                Err(FailureKind::NoMedia),
            ),
        ] {
            for (ffmpeg, expected) in [(false, without), (true, with)] {
                let expected = expected.map(str::to_owned);
                for selector in [DEFAULT_FORMAT, &Preset::Best.selector()] {
                    let taken = picked_with(&page, selector, ffmpeg, &Playlists::default());
                    assert_eq!(taken, expected, "{what}, {selector}, ffmpeg: {ffmpeg}");
                }
            }
        }
    }

    #[test]
    fn every_quality_takes_the_sound_of_a_media_without_a_picture() {
        let page = info(vec![sound("low"), sound("high")]);
        for selector in [
            DEFAULT_FORMAT.to_owned(),
            DEFAULT_SELECTOR.to_owned(),
            Preset::MaxHeight(480).selector(),
            Preset::Compatible.selector(),
            Preset::Audio.selector(),
        ] {
            assert!(picked(&page, &selector).is_ok(), "{selector}");
        }
        // Who asks for a picture is not given a song.
        assert_eq!(picked(&page, "bv"), Err(FailureKind::Other));
        // One that cannot be had says why.
        let page = info(vec![codec(
            hls("a", FormatKind::AudioOnly, None),
            "webm",
            "opus",
        )]);
        let alike = [DEFAULT_FORMAT, DEFAULT_SELECTOR].map(|selector| picked(&page, selector));
        assert_eq!(alike[0], alike[1]);
    }

    #[test]
    fn audio_alone_downloads_as_audio() {
        let page = info(vec![sound("low"), sound("high")]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "high");
    }

    #[test]
    fn a_stream_is_taken_by_what_its_playlist_tells() {
        let kit = Kit::of_test(false);
        let page = info(vec![
            hls("low", FormatKind::Muxed, Some(360)),
            hls("high", FormatKind::Muxed, Some(720)),
            file("240", 240),
        ]);
        // Not read yet: hoped for.
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "high");
        let read = |pieces: &[(usize, Pieces)]| {
            let mut playlists = Playlists::default();
            for (index, pieces) in pieces {
                playlists.add(&page.formats[*index], pieces.clone());
            }
            playlists
        };
        let mp4 = Pieces::In(Some(Container::Mp4));
        let ts = Pieces::In(Some(Container::Ts));
        let webm = Pieces::In(Some(Container::WebM));
        let bare = Pieces::In(None);
        let protected = Pieces::No(ExtractError::Drm.into());
        for (pieces, ffmpeg, expected) in [
            (vec![(1, mp4)], false, "high"),
            (vec![(1, ts.clone())], false, "high"),
            (vec![(1, ts)], true, "high"),
            (vec![(1, webm)], false, "high"),
            (vec![(1, bare.clone())], true, "high"),
            // What is in no container is for ffmpeg.
            (vec![(1, bare.clone())], false, "low"),
            (vec![(1, bare.clone()), (0, bare.clone())], false, "240"),
            // What is not protected is there for everybody.
            (vec![(1, protected.clone()), (0, protected)], true, "240"),
        ] {
            let playlists = read(&pieces);
            let found = picked_with(&page, DEFAULT_FORMAT, ffmpeg, &playlists);
            assert_eq!(found.unwrap(), expected, "{pieces:?}");
        }

        let only = info(vec![hls("high", FormatKind::Muxed, Some(720))]);
        let playlists = read(&[(1, bare)]);
        let selector = Selector::parse(DEFAULT_FORMAT).unwrap();
        let offered = Offered::new(&only, &kit, &playlists);
        let failure = offered.pick(&selector).unwrap_err();
        assert_eq!(failure.kind, FailureKind::NeedsFfmpeg);
        assert!(!failure.message.contains("join"), "{}", failure.message);
    }

    #[test]
    fn a_few_playlists_that_agree_tell_for_the_rest() {
        let formats: Vec<Format> = (1..=20)
            .map(|n| hls(&n.to_string(), FormatKind::Muxed, Some(n * 10)))
            .collect();
        // What only ffmpeg takes.
        let ogg = Pieces::In(Some(Container::Ogg));
        let mp4 = Pieces::In(Some(Container::Mp4));
        let protected = Pieces::No(ExtractError::Drm.into());
        let read = |pieces: &[&Pieces]| {
            let mut playlists = Playlists::default();
            for (format, pieces) in formats.iter().zip(pieces) {
                playlists.add(format, Pieces::clone(pieces));
            }
            playlists
        };
        for (pieces, guess) in [
            (vec![&ogg, &ogg], None),
            (vec![&ogg, &ogg, &ogg], Some(Some(Container::Ogg))),
            (vec![&mp4, &ogg, &ogg, &ogg], None),
            (vec![&ogg, &ogg, &ogg, &protected], None),
            (vec![&protected, &protected, &protected], None),
        ] {
            assert_eq!(read(&pieces).guess(&formats[19]), guess, "{pieces:?}");
        }
        let playlists = read(&[&ogg, &ogg, &ogg]);
        // Of the sound they tell nothing, and it has not been read itself.
        let audio = hls("a", FormatKind::AudioOnly, None);
        assert_eq!(playlists.guess(&audio), None);
        assert!(playlists.lack(&formats[19]) && !playlists.lack(&formats[0]));
        assert!(!playlists.lack(&file("f", 100)));

        // What they tell is enough for a yes. For a no it is not: then the
        // format is hoped for until its own playlist has been read.
        let page = info(formats.clone());
        for (ffmpeg, unsure) in [(true, None), (false, Some("20"))] {
            let kit = Kit::of_test(ffmpeg);
            let offered = Offered::new(&page, &kit, &playlists);
            let pick = offered.chosen(vec!["20".into()]).unwrap();
            let format = offered.unsure(&pick).map(|f| &*f.id);
            assert_eq!(format, unsure, "with ffmpeg: {ffmpeg}");
        }
        assert_eq!(
            picked_with(&page, DEFAULT_FORMAT, false, &playlists).unwrap(),
            "20"
        );
    }

    /// A track of the manifest `/film.mpd`.
    fn track(id: &str, kind: FormatKind, height: Option<u32>) -> Format {
        let mut track = format(id, kind, Protocol::Dash, height);
        track.url = Url::parse("https://cdn.example/film.mpd").unwrap();
        track.track = Some(id.into());
        track
    }

    #[test]
    fn dash_tracks_count_like_files_and_other_streams() {
        let (picture, voice) = (FormatKind::VideoOnly, FormatKind::AudioOnly);
        let film = || {
            vec![
                track("d360", picture, Some(360)),
                track("d1080", picture, Some(1080)),
                track("da", voice, None),
            ]
        };
        let page = info(film());
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "d1080+da");
        let small = "b[height<=360]/bv[height<=360]+ba";
        assert_eq!(picked(&page, small).unwrap(), "d360+da");
        assert_eq!(picked(&page, "ba").unwrap(), "da");

        // The best pair goes before a poorer single file, and not before a
        // better one.
        let page = info([vec![file("720", 720)], film()].concat());
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "d1080+da");
        let page = info([film(), vec![file("2160", 2160)]].concat());
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "2160");
        // The two of a pair may come in different ways.
        let page = info(vec![track("d", picture, Some(1080)), sound("a")]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "d+a");
    }

    #[test]
    fn a_dash_pair_for_ffmpeg_gives_way_to_one_for_us() {
        let (picture, voice) = (FormatKind::VideoOnly, FormatKind::AudioOnly);
        // Codecs that only ffmpeg copies.
        let theora = codec(track("theora", picture, Some(2160)), "mp4", "theora");
        let dolby = Format {
            tbr_kbps: Some(160),
            ..codec(track("dolby", voice, None), "m4a", "ec-3")
        };
        let h264 = codec(track("h264", picture, Some(1080)), "mp4", "avc1.640028");
        let aac = codec(track("aac", voice, None), "m4a", "mp4a.40.2");
        let none = Playlists::default();
        let page = info(vec![theora.clone(), dolby.clone(), h264, aac]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "h264+aac");
        let best = picked_with(&page, DEFAULT_FORMAT, true, &none).unwrap();
        assert_eq!(best, "theora+dolby");
        let page = info(vec![theora, dolby]);
        let failure = why(&page, DEFAULT_FORMAT);
        assert_eq!(failure.kind, FailureKind::NeedsFfmpeg);
        assert!(failure.message.contains("ffmpeg"), "{}", failure.message);
        // This sound alone is for nobody, and ffmpeg is not to blame for it.
        let failure = why(&page, "ba");
        assert_eq!(failure.kind, FailureKind::Unsupported);
        assert!(!failure.message.contains("ffmpeg"), "{}", failure.message);
        // WebM needs nobody.
        let vp9 = codec(track("vp9", picture, Some(2160)), "webm", "vp09.00.50.08");
        let opus = codec(track("opus", voice, None), "webm", "opus");
        let page = info(vec![vp9, opus]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "vp9+opus");
    }

    #[test]
    fn one_manifest_says_nothing_about_another() {
        let picture = FormatKind::VideoOnly;
        let tracks: Vec<Format> = (1..=5)
            .map(|n| track(&n.to_string(), picture, Some(n * 100)))
            .collect();
        let mut playlists = Playlists::default();
        for track in &tracks[..4] {
            playlists.add(track, Pieces::No(ExtractError::Drm.into()));
        }
        assert_eq!(playlists.told(&tracks[4]), None);
        assert!(playlists.lack(&tracks[4]) && !playlists.lack(&tracks[3]));
        // Nor about HLS, of the same media.
        let stream = hls("h", picture, Some(720));
        assert_eq!(playlists.told(&stream), None);
    }

    /// A manifest as one format, which no extractor has taken apart.
    fn whole(id: &str) -> Format {
        format(id, FormatKind::VideoOnly, Protocol::Dash, Some(1080))
    }

    #[test]
    fn a_manifest_that_was_not_taken_apart_is_no_candidate() {
        let page = info(vec![whole("mpd")]);
        let failure = why(&page, DEFAULT_FORMAT);
        assert_eq!(failure.kind, FailureKind::NeedsStreams);
        assert!(failure.message.contains("DASH"), "{}", failure.message);

        // Its sound is a file and not the media.
        let page = info(vec![whole("mpd"), sound("a")]);
        assert_eq!(
            picked(&page, DEFAULT_FORMAT),
            Err(FailureKind::NeedsStreams)
        );
        assert_eq!(picked(&page, "ba").unwrap(), "a");

        let page = info(vec![whole("mpd"), video("v720", 720), sound("a")]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "v720+a");
    }

    #[test]
    fn a_video_whose_sound_cannot_be_had_is_not_saved_silent() {
        let mut far = sound("a");
        far.protocol = Protocol::Dash;
        let page = info(vec![video("v720", 720), far]);
        for selector in [
            DEFAULT_FORMAT.to_owned(),
            DEFAULT_SELECTOR.to_owned(),
            Preset::MaxHeight(1080).selector(),
            Preset::Compatible.selector(),
        ] {
            assert_eq!(
                picked(&page, &selector),
                Err(FailureKind::NeedsStreams),
                "{selector}"
            );
        }
        // Asked for by name, the picture alone is what the user wants.
        assert_eq!(picked(&page, "bv").unwrap(), "v720");
        assert_eq!(picked(&page, "v720").unwrap(), "v720");
    }

    #[test]
    fn a_stream_chosen_by_its_id_says_why_whatever_else_there_is() {
        let kit = Kit::of_test(false);
        let bare = Pieces::In(None);
        let ogg = Pieces::In(Some(Container::Ogg));
        let drm = Pieces::No(ExtractError::Drm.into());
        let live = Pieces::No(Failure::new(FailureKind::Unsupported, "a live stream"));
        let stream = |kind| hls("s", kind, Some(720));
        for (stream, pieces, kind) in [
            (
                stream(FormatKind::Muxed),
                Some(&bare),
                FailureKind::NeedsFfmpeg,
            ),
            (
                stream(FormatKind::VideoOnly),
                Some(&bare),
                FailureKind::NeedsFfmpeg,
            ),
            // No ffmpeg finds these two in there.
            (
                stream(FormatKind::Muxed),
                Some(&ogg),
                FailureKind::Unsupported,
            ),
            (stream(FormatKind::Muxed), Some(&drm), FailureKind::Drm),
            (
                stream(FormatKind::VideoOnly),
                Some(&live),
                FailureKind::Unsupported,
            ),
            (whole("s"), None, FailureKind::NeedsStreams),
        ] {
            let mut playlists = Playlists::default();
            if let Some(pieces) = pieces {
                playlists.add(&stream, pieces.clone());
            }
            let alone = vec![stream.clone()];
            let with_file = vec![stream.clone(), file("mp4", 360)];
            let with_all = vec![stream, file("mp4", 360), video("v", 720), sound("a")];
            for formats in [alone, with_file, with_all] {
                let page = info(formats);
                let offered = Offered::new(&page, &kit, &playlists);
                let by_selector = offered.pick(&Selector::parse("s").unwrap()).unwrap_err();
                let Err(CoreError::Failed(by_id)) = offered.chosen(vec!["s".into()]) else {
                    panic!("{kind:?} was taken");
                };
                assert_eq!(by_selector.kind, kind, "{by_selector}");
                assert_eq!(by_id, by_selector);
            }
        }
    }

    #[test]
    fn what_cannot_be_chosen_says_why() {
        let mut protected = info(vec![file("720", 720)]);
        protected.drm = true;
        assert_eq!(picked(&protected, DEFAULT_FORMAT), Err(FailureKind::Drm));
        assert_eq!(
            picked(&info(vec![]), DEFAULT_FORMAT),
            Err(FailureKind::NoMedia)
        );
        let page = info(vec![file("720", 720)]);
        assert_eq!(picked(&page, "b[height<=100]"), Err(FailureKind::Other));
    }

    #[test]
    fn remembered_formats_are_taken_again_or_reported_gone() {
        let kit = Kit::of_test(false);
        let none = Playlists::default();
        let remembered = |ids: &[&str], label: &str| FormatPick {
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            label: label.into(),
        };
        let page = info(vec![
            sound("a"),
            file("720", 720),
            file("360", 360),
            video("v", 1080),
        ]);
        let offered = Offered::new(&page, &kit, &none);
        for ids in [vec!["360"], vec!["v", "a"]] {
            let again = offered.same(&remembered(&ids, "")).unwrap();
            assert_eq!(again.summary().ids, ids);
        }

        let without = info(vec![file("720", 720), video("v", 1080)]);
        let offered = Offered::new(&without, &kit, &none);
        for ids in [vec!["360"], vec!["v", "a"], vec![]] {
            let failure = offered.same(&remembered(&ids, "360p mp4")).unwrap_err();
            assert_eq!(failure.kind, FailureKind::FormatGone);
            assert_eq!(
                failure.message,
                "the format this download started with (360p mp4) is no longer offered"
            );
        }
    }

    #[test]
    fn a_user_chooses_one_format_or_a_video_and_its_sound() {
        let kit = Kit::of_test(false);
        let none = Playlists::default();
        let page = info(vec![
            file("720", 720),
            video("v", 1080),
            video("w", 480),
            sound("a"),
            codec(video("vp9", 2160), "mp4", VP9),
        ]);
        let chosen = |ids: &[&str]| {
            Offered::new(&page, &kit, &none).chosen(ids.iter().map(|id| id.to_string()).collect())
        };
        for (ids, taken, label) in [
            (vec!["720"], vec!["720"], "720p mp4"),
            (vec!["v", "a"], vec!["v", "a"], "1080p mp4"),
            (vec!["a", "v"], vec!["v", "a"], "1080p mp4"),
            (vec!["v"], vec!["v"], "1080p mp4, no sound"),
            (vec!["a"], vec!["a"], "audio m4a"),
        ] {
            let pick = chosen(&ids).unwrap();
            assert_eq!(
                (pick.ids, pick.label.as_str()),
                (
                    taken.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                    label
                )
            );
        }
        for ids in [
            vec![],
            vec!["none"],
            vec!["v", "none"],
            vec!["v", "v"],
            vec!["v", "w"],
            vec!["720", "a"],
            vec!["v", "w", "a"],
        ] {
            assert!(
                matches!(chosen(&ids), Err(CoreError::InvalidFormat(_))),
                "{ids:?}"
            );
        }
        let Err(CoreError::Failed(failure)) = chosen(&["vp9", "a"]) else {
            panic!("needs ffmpeg");
        };
        assert_eq!(failure.kind, FailureKind::NeedsFfmpeg);
    }

    #[test]
    fn labels_are_short() {
        let kit = Kit::of_test(true);
        let none = Playlists::default();
        let label = |format: Format| {
            let id = format.id.clone();
            let page = info(vec![format, sound("sound"), video("video", 1080)]);
            let offered = Offered::new(&page, &kit, &none);
            offered.chosen(vec![id]).unwrap().label
        };
        assert_eq!(label(file("a", 1080)), "1080p mp4");
        assert_eq!(label(video("a", 720)), "720p mp4, no sound");
        assert_eq!(label(sound("a")), "audio m4a");
        assert_eq!(label(hls("a", FormatKind::Muxed, Some(720))), "720p mp4");
        // Portrait: the short side is the quality.
        let mut portrait = file("a", 1920);
        portrait.width = Some(1080);
        assert_eq!(label(portrait), "1080p mp4");
        let mut unknown = file("a", 0);
        (unknown.width, unknown.height) = (None, None);
        assert_eq!(label(unknown), "mp4");
    }
}
