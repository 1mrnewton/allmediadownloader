//! From a track to the list of pieces to bring to disk. No I/O.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use allmedia_dash::{
    Addressing, ByteRange, DashError, Resource, SegmentBase, SegmentIndex, Segments,
};
use url::Url;

use super::{
    shared,
    tracks::{Part, container},
};
use crate::{
    Container, Limits, PeriodTimes, PieceId, StreamError,
    aside::Wanted,
    pieces::{self, Layout, Piece},
    request::is_http,
};

/// How many segments are listed between two looks at whether anybody still
/// waits for the list.
const SEGMENTS_BETWEEN_CHECKS: usize = 1024;

const INITS_DIFFER: StreamError =
    StreamError::Unsupported("a stream whose initialization section changes part way through");
const WHOLE_FILES: StreamError =
    StreamError::Unsupported("a stream made of several complete files, one after the other");

/// One period of a track, written out.
#[derive(Debug)]
pub(super) struct Section {
    init: Option<Resource>,
    pub(super) segments: Vec<Segment>,
    duration: Duration,
    /// How long the period is, when that is known.
    period: Option<Duration>,
    /// Where on the media's own clock the period starts, in seconds.
    pub(super) offset: f64,
    /// When it starts in the whole stream, in seconds, when that is known.
    start: Option<f64>,
    /// See [`Layout::last_may_be_missing`].
    last_may_be_missing: Option<Duration>,
    /// The one segment is a complete file, or should be.
    whole: bool,
    /// Transport stream segments, which need nothing in front of them.
    is_ts: bool,
    /// Set when the file may have an index to cut it up by.
    pub(super) file: Option<SegmentBase>,
    /// Another period uses that file too.
    is_shared: bool,
}

#[derive(Debug)]
pub(super) struct Segment {
    pub(super) url: Url,
    pub(super) range: Option<ByteRange>,
    /// When it starts, in seconds from the start of the period, and how many
    /// it lasts: as far as the manifest says.
    pub(super) start: Option<f64>,
    pub(super) duration: Option<f64>,
}

/// What a track takes of the limits so far.
#[derive(Debug)]
pub(super) struct Room {
    max_segments: usize,
    max_resolved_bytes: u64,
    segments: usize,
    link_bytes: u64,
}

impl Room {
    pub(super) fn new(limits: &Limits) -> Self {
        Self {
            max_segments: limits.max_segments,
            max_resolved_bytes: limits.max_resolved_bytes,
            segments: 0,
            link_bytes: 0,
        }
    }

    /// Takes room for `url`. A text that grows gets up to twice the room it
    /// needs, so that is what is counted.
    fn link(&mut self, url: &Url) -> Result<(), StreamError> {
        self.link_bytes = self
            .link_bytes
            .saturating_add(2 * url.as_str().len() as u64);
        let limit = self.max_resolved_bytes;
        if self.link_bytes > limit {
            return Err(StreamError::LinksTooLarge { limit });
        }
        Ok(())
    }

    fn segment(&mut self, url: &Url) -> Result<(), StreamError> {
        self.segments += 1;
        let limit = self.max_segments;
        if self.segments > limit {
            return Err(StreamError::TooManySegments { limit });
        }
        self.link(url)
    }
}

/// Writes out every link of the track. A file with an index is one segment
/// for now: see [`cut`].
pub(super) fn sections(
    parts: &[Part<'_>],
    whole: Option<Duration>,
    limits: &Limits,
    wanted: &Wanted,
) -> Result<Vec<Section>, StreamError> {
    let mut room = Room::new(limits);
    let mut sections = Vec::with_capacity(parts.len());
    for part in parts {
        let addressing = &part.representation.addressing;
        let segments = addressing.segments().map_err(|error| match error {
            // It goes on for as long as somebody adds to it.
            DashError::UnknownEnd { .. } => StreamError::Live,
            other => StreamError::Manifest(other),
        })?;
        let known = part.period.duration.or(whole.filter(|_| parts.len() == 1));
        let mut section = section(segments, known, false, &mut room, wanted)?;
        section.offset = addressing.time_offset();
        let start = part.period.start.map(|start| start.as_secs_f64());
        // The first of all needs no word about it.
        section.start = start.or(sections.is_empty().then_some(0.0));
        let mime_type = part.representation.mime_type.as_deref();
        section.is_ts = container(mime_type) == Container::MpegTs;
        section.whole = matches!(&section.segments[..], [only] if only.range.is_none())
            && !matches!(addressing, Addressing::SegmentTemplate(_));
        // A period with nothing in it is no rounding mistake.
        let may_be_missing = matches!(addressing, Addressing::SegmentTemplate(template)
            if template.last_may_be_missing() && section.segments.len() > 1);
        if !may_be_missing {
            section.last_may_be_missing = None;
        }
        if let Addressing::SegmentBase(base) = addressing {
            section.file = base.index_range.is_some().then(|| base.clone());
        }
        sections.push(section);
    }
    let mut users: HashMap<Url, usize> = HashMap::new();
    for file in sections.iter().filter_map(|section| section.file.as_ref()) {
        *users.entry(file.url.clone()).or_default() += 1;
    }
    for section in &mut sections {
        let file = section.file.as_ref();
        section.is_shared = file.is_some_and(|file| users[&file.url] > 1);
    }
    // Checked before the first request, that for an index included.
    for section in &sections {
        if let Some(init) = &section.init {
            check_link(&init.url, PieceId::Init, limits)?;
        }
    }
    let segments = sections.iter().flat_map(|section| &section.segments);
    for (index, segment) in segments.enumerate() {
        check_link(&segment.url, PieceId::Segment(index), limits)?;
    }
    Ok(sections)
}

fn check_link(url: &Url, piece: PieceId, limits: &Limits) -> Result<(), StreamError> {
    let piece = Some(piece);
    if !is_http(url) {
        return Err(StreamError::BadLink { piece });
    }
    let limit = limits.max_link_bytes;
    if url.as_str().len() > limit {
        return Err(StreamError::LinkTooLong { piece, limit });
    }
    Ok(())
}

/// Goes through a list to its end. `known` is how long the period is.
/// `only_played` leaves out what does not play in it.
fn section(
    list: Segments<'_>,
    known: Option<Duration>,
    only_played: bool,
    room: &mut Room,
    wanted: &Wanted,
) -> Result<Section, StreamError> {
    let init = list.initialization().cloned();
    if let Some(init) = &init {
        room.link(&init.url)?;
    }
    let left = room.max_segments.saturating_sub(room.segments);
    let mut segments = Vec::with_capacity(list.size_hint().0.min(left));
    let mut seconds = Some(0.0);
    let mut last = None;
    let period = known.map(|known| known.as_secs_f64());
    for (index, segment) in list.enumerate() {
        if index % SEGMENTS_BETWEEN_CHECKS == 0 {
            wanted.check()?;
        }
        let piece = PieceId::Segment(room.segments);
        let segment = segment.map_err(|cause| match cause {
            DashError::LinkTooLong { .. } => StreamError::LinkTooLong {
                piece: Some(piece),
                limit: allmedia_dash::Limits::MAX_LINK_BYTES,
            },
            cause => StreamError::PieceLink { piece, cause },
        })?;
        let segment = Segment {
            // A link that was put together has room for up to twice its
            // length. A copy has none to spare.
            url: segment.url.clone(),
            range: segment.byte_range,
            start: segment.start,
            duration: segment.duration,
        };
        if only_played && !segment.plays_in(period) {
            continue;
        }
        room.segment(&segment.url)?;
        last = segment.duration;
        seconds = seconds.zip(segment.duration).map(|(sum, more)| sum + more);
        segments.push(segment);
    }
    let time = |seconds: f64| Duration::try_from_secs_f64(seconds).ok();
    let mut duration = seconds.and_then(time).or(known).unwrap_or_default();
    let mut last = last.and_then(time).unwrap_or_default();
    let before_last = duration.saturating_sub(last);
    // Some may lie past the end of the period, and those don't play.
    let start = |segment: Option<&Segment>| segment.and_then(|segment| segment.start);
    let goes_past = (start(segments.first()).zip(start(segments.last())))
        .zip(period)
        .is_some_and(|((first, last), end)| first < end && end <= last);
    // One duration for all segments is as a rule too long for the last one:
    // it ends where the period does.
    if let Some(known) = known
        && (goes_past || before_last < known)
        && known < duration
    {
        duration = known;
        last = known.saturating_sub(before_last);
    }
    Ok(Section {
        init,
        segments,
        duration,
        period: known,
        offset: 0.0,
        start: None,
        last_may_be_missing: Some(last),
        whole: false,
        is_ts: false,
        file: None,
        is_shared: false,
    })
}

impl Section {
    /// How many segments it lists.
    pub(super) fn len(&self) -> usize {
        self.segments.len()
    }

    /// How long the period is.
    pub(super) fn seconds(&self) -> Option<f64> {
        self.period.map(|period| period.as_secs_f64())
    }

    /// Counts only what the period plays of its segments.
    pub(super) fn time_what_plays(&mut self) {
        let period = self.seconds();
        let played = self
            .segments
            .iter()
            .map(|segment| segment.played_in(period));
        let seconds = played.sum::<Option<f64>>();
        if let Some(sum) = seconds.and_then(|sum| Duration::try_from_secs_f64(sum).ok()) {
            self.duration = sum;
        }
    }

    /// Takes out the segments at these places, which are in order.
    pub(super) fn remove(&mut self, places: &[usize]) {
        let count = self.segments.len();
        if places.last().is_some_and(|last| last + 1 == count) {
            self.last_may_be_missing = None;
        }
        let mut places = places.iter().peekable();
        let mut place = 0..count;
        self.segments
            .retain(|_| places.next_if_eq(&&place.next().unwrap_or(count)).is_none());
    }
}

/// Cuts a file up by the index that was read from it. It stays one whole file
/// when the index does not fit, or has nothing the period plays. Of a file
/// that other periods use as well only that is listed. `room` counts the
/// pieces of all such files, so that their lists stay in bounds before
/// [`layout`] counts everything.
pub(super) fn cut(
    whole: Section,
    index: &SegmentIndex,
    room: &mut Room,
    wanted: &Wanted,
) -> Result<Section, StreamError> {
    let Some(file) = &whole.file else {
        return Ok(whole);
    };
    let Ok(segments) = file.segments(index) else {
        return Ok(whole);
    };
    let mut section = section(segments, whole.period, whole.is_shared, room, wanted)?;
    if section.segments.is_empty() {
        return Ok(whole);
    }
    section.last_may_be_missing = None;
    section.offset = whole.offset;
    section.start = whole.start;
    if whole.is_shared {
        section.time_what_plays();
    }
    Ok(section)
}

/// Puts the periods one after the other. `stream` is the caller's word for
/// what the stream is, and `track` which track of it.
pub(super) fn layout(
    sections: Vec<Section>,
    limits: &Limits,
    stream: Option<&str>,
    track: &str,
) -> Result<Layout, StreamError> {
    let mut sections: Vec<Section> = sections
        .into_iter()
        .filter(|section| !section.segments.is_empty())
        .collect();
    let mut room = Room::new(limits);
    for section in &sections {
        for segment in &section.segments {
            room.segment(&segment.url)?;
        }
    }
    if sections.len() > 1 {
        let complete = |section: &Section| section.init.is_none() && !section.is_ts;
        if sections.iter().all(complete) {
            return Err(WHOLE_FILES);
        }
        let has_init = |section: &Section| section.init.is_some();
        if sections.iter().any(has_init) && !sections.iter().all(has_init) {
            return Err(INITS_DIFFER);
        }
        shared::keep_what_plays(&mut sections)?;
    }
    let Some(last) = sections.last() else {
        return Err(StreamError::NoSegments);
    };
    let last_may_be_missing = last.last_may_be_missing;

    // One text for the stream and the track in it. The length in front keeps
    // the end of one from being taken for the start of the other.
    let stream = stream.map(|text| format!("{} {text}{track}", text.len()));
    let piece = |id, url: Url, range: Option<ByteRange>, name: String, seconds, refuse_page| {
        let range = range.map(|range| allmedia_hls::ByteRange {
            length: range.length,
            offset: range.offset,
        });
        Piece {
            id,
            identity: pieces::identity(stream.as_deref(), &url, range),
            url,
            range,
            name,
            key: None,
            seconds,
            refuse_page,
        }
    };

    let mut pieces = Vec::with_capacity(room.segments + 1);
    // Most often all periods name the same section.
    let mut seen = HashSet::new();
    for init in sections.iter().filter_map(|section| section.init.as_ref()) {
        let range = init.byte_range.map(|range| (range.offset, range.length));
        if !seen.insert((init.url.as_str(), range)) {
            continue;
        }
        let extension = pieces::extension(&init.url);
        let name = match pieces.len() {
            0 => format!("init.{extension}"),
            more => format!("init-{more:06}.{extension}"),
        };
        let (url, range) = (init.url.clone(), init.byte_range);
        pieces.push(piece(PieceId::Init, url, range, name, Some(0.0), false));
    }
    let inits = pieces.len();

    let mut discontinuities = Vec::new();
    let mut periods = Vec::with_capacity(sections.len());
    let mut duration = Duration::ZERO;
    for section in sections {
        let start = pieces.len() - inits;
        if start > 0 {
            discontinuities.push(start);
        }
        periods.push(PeriodTimes {
            first: start,
            start: section.start,
            shift: section.start.map(|start| start - section.offset),
            end: section
                .start
                .zip(section.seconds())
                .map(|(at, more)| at + more),
        });
        duration = duration.saturating_add(section.duration);
        for (segment, index) in section.segments.into_iter().zip(start..) {
            let name = format!("seg-{index:06}.{}", pieces::extension(&segment.url));
            let id = PieceId::Segment(index);
            let Segment { url, range, .. } = segment;
            pieces.push(piece(id, url, range, name, segment.duration, section.whole));
        }
    }
    pieces::check(&pieces, limits)?;
    Ok(Layout {
        pieces,
        inits,
        duration,
        discontinuities,
        periods,
        last_may_be_missing,
        bandwidth: None,
    })
}
