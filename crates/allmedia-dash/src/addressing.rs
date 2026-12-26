//! Where a stream's bytes are, and the list of pieces to fetch.

use std::sync::Arc;
use std::time::Duration;

use url::{Position, Url};

use crate::Limits;
use crate::error::{DashError, IndexError};
use crate::index::{IndexReference, SegmentIndex};
use crate::template::Template;

/// A part of a file: `length` bytes starting at `offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    /// How many bytes. The parser never makes a range of none.
    pub length: u64,
    /// Where the first byte is, counted from the start of the file.
    pub offset: u64,
}

impl ByteRange {
    /// The offset just past the last byte. The parser never makes a range
    /// whose end does not fit 64 bits.
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.length)
    }

    /// Reads `first-last`, both included, the way HTTP writes a range.
    pub(crate) fn from_text(text: &str) -> Option<Self> {
        let (first, last) = text.split_once('-')?;
        let (first, last) = (whole(first.trim())?, whole(last.trim())?);
        // The end, one past the last byte, must fit as well.
        let end = last.checked_add(1)?;
        Some(Self {
            length: end.checked_sub(first).filter(|length| *length > 0)?,
            offset: first,
        })
    }
}

/// Reads a whole number without a sign.
pub(crate) fn whole(text: &str) -> Option<u64> {
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Resolves a link of the element on this line.
pub(crate) fn join(base: &Url, link: &str, line: usize) -> Result<Url, DashError> {
    if link.len() > Limits::MAX_LINK_BYTES {
        return Err(DashError::LinkTooLong { line });
    }
    let url = base
        .join(link)
        .map_err(|_| DashError::InvalidUrl { line })?;
    // The address above adds to it, and so do characters that are written as
    // three bytes each.
    if url.as_str().len() > Limits::MAX_LINK_BYTES {
        return Err(DashError::LinkTooLong { line });
    }
    Ok(url)
}

/// What a link that leads to the manifest is refused with. The manifest's
/// server answers it, and the XML would be saved as the media.
const ITSELF: &str = "the link leads back to the manifest itself";

/// What links are resolved against, and the one address none may lead to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Links {
    pub(crate) base: Arc<Url>,
    /// Where the manifest itself is.
    pub(crate) manifest: Arc<Url>,
}

impl Links {
    /// Resolves the link of a media file in `element` on this line.
    pub(crate) fn file(
        &self,
        link: &str,
        line: usize,
        element: &'static str,
    ) -> Result<Url, DashError> {
        let url = join(&self.base, link, line)?;
        if self.is_manifest(&url) {
            return Err(DashError::InvalidElement {
                line,
                element,
                reason: ITSELF,
            });
        }
        Ok(url)
    }

    /// Whether `url` is the manifest's address. Another query makes another
    /// file of a script, but not of an `.mpd`.
    pub(crate) fn is_manifest(&self, url: &Url) -> bool {
        let path = url.path().as_bytes();
        let is_mpd = path
            .last_chunk::<4>()
            .is_some_and(|end| end.eq_ignore_ascii_case(b".mpd"));
        let end = if is_mpd {
            Position::AfterPath
        } else {
            // A fragment is never sent.
            Position::AfterQuery
        };
        url[..end] == self.manifest[..end]
    }
}

/// A file, or a part of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// Where the file is.
    pub url: Url,
    /// The part of it that is meant, or `None` for the whole file.
    pub byte_range: Option<ByteRange>,
}

impl Resource {
    /// Why this initialization section and the segment at `url` cannot both
    /// be written to one file: one of them is the whole file the other is in.
    pub(crate) fn overlaps(&self, url: &Url, range: Option<ByteRange>) -> Option<&'static str> {
        match (self.byte_range, range) {
            _ if self.url != *url => None,
            (None, _) => Some("the initialization section is the whole file the segments are in"),
            (_, None) => Some("a segment is the whole file the initialization section is in"),
            _ => None,
        }
    }
}

/// The four ways a manifest says where a stream's bytes are.
///
/// [`Addressing::segments`] turns any of them into a list of links. The
/// difference matters only for [`Addressing::SegmentBase`], where the list
/// of pieces is in the media file itself.
#[derive(Debug, Clone, PartialEq)]
pub enum Addressing {
    /// One file, and nothing about what is in it: a `BaseURL` alone.
    SingleFile(SingleFile),
    /// One file with an index inside it.
    SegmentBase(SegmentBase),
    /// Every segment written out.
    SegmentList(SegmentList),
    /// A pattern the links are made from.
    SegmentTemplate(SegmentTemplate),
}

impl Addressing {
    /// What to fetch, in order. See [`Representation::segments`], which is
    /// the same list.
    ///
    /// # Errors
    ///
    /// [`DashError::UnknownEnd`] when the number of segments depends on the
    /// end of a period that has none.
    ///
    /// [`Representation::segments`]: crate::Representation::segments
    pub fn segments(&self) -> Result<Segments<'_>, DashError> {
        Ok(match self {
            Self::SingleFile(file) => Segments::whole_file(&file.url, file.period, None),
            Self::SegmentBase(base) => {
                // The file holds its own initialization section, unless the
                // manifest names another file for it.
                let elsewhere = base
                    .initialization
                    .clone()
                    .filter(|section| section.url != base.url);
                Segments::whole_file(&base.url, base.period, elsewhere)
            }
            Self::SegmentList(list) => Segments {
                initialization: list.initialization.clone(),
                left: list.entries.len() as u64,
                walk: Walk::List {
                    list,
                    clock: Clock::new(&list.schedule, list.entries.len() as u64),
                },
            },
            Self::SegmentTemplate(template) => {
                let count = template.count.ok_or(DashError::UnknownEnd {
                    line: template.line,
                })?;
                Segments {
                    initialization: template.initialization.clone(),
                    left: count,
                    walk: Walk::Template {
                        template,
                        clock: Clock::new(&template.schedule, count),
                        number: template.start_number,
                    },
                }
            }
        })
    }

    /// The memory its links and link patterns take at most, not counting what
    /// is shared with other representations. A link grows while it is put
    /// together and ends up with room for up to twice its length.
    pub(crate) fn link_bytes(&self) -> usize {
        let section = |section: &Option<Resource>| {
            let section = section.as_ref();
            section.map_or(0, |section| section.url.as_str().len())
        };
        match self {
            Self::SingleFile(file) => 2 * file.url.as_str().len(),
            Self::SegmentBase(base) => {
                2 * (base.url.as_str().len() + section(&base.initialization))
            }
            Self::SegmentList(list) => 2 * section(&list.initialization),
            Self::SegmentTemplate(template) => {
                2 * section(&template.initialization) + template.media.bytes()
            }
        }
    }

    /// `presentationTimeOffset` in seconds: the time on the media's own clock
    /// at which the period starts. Added to [`Segment::start`] it gives the
    /// segment's place in the media, whichever period lists it.
    pub fn time_offset(&self) -> f64 {
        let (offset, timescale) = match self {
            Self::SingleFile(_) => return 0.0,
            Self::SegmentBase(base) => (base.presentation_time_offset, base.timescale),
            Self::SegmentList(list) => (list.schedule.offset, list.schedule.timescale),
            Self::SegmentTemplate(template) => {
                (template.presentation_time_offset, template.timescale)
            }
        };
        offset as f64 / timescale as f64
    }

    /// How many segments [`Addressing::segments`] lists. `None` when that
    /// is not known.
    pub fn segment_count(&self) -> Option<u64> {
        match self {
            Self::SingleFile(_) | Self::SegmentBase(_) => Some(1),
            Self::SegmentList(list) => Some(list.entries.len() as u64),
            Self::SegmentTemplate(template) => template.count,
        }
    }
}

/// A complete file.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SingleFile {
    /// Where it is.
    pub url: Url,
    pub(crate) period: Option<Duration>,
}

/// A complete file that begins with an index of its pieces.
///
/// It can be fetched whole. To fetch it in pieces, get
/// [`SegmentBase::index_range`], read it with [`read_sidx`] and hand the
/// result to [`SegmentBase::segments`].
///
/// [`read_sidx`]: crate::read_sidx
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SegmentBase {
    /// Where the file is.
    pub url: Url,
    /// Where in the file the index is. `None` when the manifest does not
    /// say so in a way that can be read.
    pub index_range: Option<ByteRange>,
    /// The initialization section: as a rule a part of the same file.
    pub initialization: Option<Resource>,
    /// Ticks in a second of [`SegmentBase::presentation_time_offset`]. The
    /// index has a timescale of its own.
    pub timescale: u64,
    /// The time on the media's own clock at which the period starts.
    pub presentation_time_offset: u64,
    pub(crate) period: Option<Duration>,
}

impl SegmentBase {
    /// The file cut into the pieces its index lists. The initialization
    /// section comes first; when the manifest does not place it, it is what
    /// lies before the index. The index itself is left out: a file put
    /// together from the pieces does not need it.
    ///
    /// # Errors
    ///
    /// When the index lists further indexes instead of media, when it does
    /// not fit this file, and when there is no telling where the
    /// initialization section is. The file can still be fetched whole.
    pub fn segments<'a>(&'a self, index: &'a SegmentIndex) -> Result<Segments<'a>, IndexError> {
        if index.references.iter().any(|piece| piece.is_index) {
            return Err(IndexError::Nested);
        }
        let first = index
            .references
            .first()
            .map_or(0, |piece| piece.range.offset);
        if self.index_range.is_some_and(|range| first <= range.offset) {
            return Err(IndexError::Invalid {
                reason: "it lists what lies before it",
            });
        }
        let before_index = || {
            let length = self.index_range.map(|range| range.offset)?;
            (length > 0).then(|| Resource {
                url: self.url.clone(),
                byte_range: Some(ByteRange { length, offset: 0 }),
            })
        };
        let initialization = self
            .initialization
            .clone()
            .or_else(before_index)
            .ok_or(IndexError::NoInitialization)?;
        let section_end = initialization.byte_range.map_or(0, |range| range.end());
        if initialization.url == self.url && section_end > first {
            return Err(IndexError::Invalid {
                reason: "it lists the initialization section as media",
            });
        }
        Ok(Segments {
            initialization: Some(initialization),
            left: index.references.len() as u64,
            walk: Walk::Index {
                file: self,
                pieces: &index.references,
            },
        })
    }
}

/// A list with every segment written out.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SegmentList {
    /// The initialization section, when the segments need one.
    pub initialization: Option<Resource>,
    /// The number of the first segment.
    pub start_number: u64,
    pub(crate) links: Links,
    pub(crate) entries: Arc<Vec<ListEntry>>,
    pub(crate) schedule: Schedule,
}

/// One `SegmentURL`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ListEntry {
    pub(crate) line: usize,
    /// `None` stands for the `BaseURL` itself.
    pub(crate) media: Option<Box<str>>,
    pub(crate) range: Option<ByteRange>,
}

impl ListEntry {
    pub(crate) fn url(&self, links: &Links) -> Result<Url, DashError> {
        match &self.media {
            Some(media) => links.file(media, self.line, "SegmentURL"),
            // Checked where the list is read.
            None => Ok(Url::clone(&links.base)),
        }
    }
}

/// A pattern the segments' links are made from.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SegmentTemplate {
    /// The initialization section, when the segments need one.
    pub initialization: Option<Resource>,
    /// The number of the first segment.
    pub start_number: u64,
    /// Ticks in a second of the times below.
    pub timescale: u64,
    /// The time on the media's own clock at which the period starts.
    pub presentation_time_offset: u64,
    pub(crate) line: usize,
    pub(crate) links: Links,
    pub(crate) media: Template,
    pub(crate) schedule: Schedule,
    /// Whether an `endNumber` has a say in the count.
    pub(crate) has_end_number: bool,
    /// How many segments. `None` when the period has no known end.
    pub(crate) count: Option<u64>,
}

/// What a [`SegmentTemplate`] is made from.
pub(crate) struct TemplateParts {
    pub(crate) line: usize,
    pub(crate) links: Links,
    pub(crate) media: Template,
    pub(crate) initialization: Option<Resource>,
    pub(crate) start_number: u64,
    pub(crate) end_number: Option<u64>,
    pub(crate) schedule: Schedule,
}

impl SegmentTemplate {
    /// Counts the segments and checks everything the list of them relies on,
    /// so that making it cannot go wrong half way.
    pub(crate) fn new(parts: TemplateParts, limits: &Limits) -> Result<Self, DashError> {
        let TemplateParts {
            line,
            links,
            media,
            initialization,
            start_number,
            end_number,
            schedule,
        } = parts;
        let invalid = |reason| DashError::InvalidElement {
            line,
            element: "SegmentTemplate",
            reason,
        };
        let too_long = || invalid("the times run past 64 bits");
        let count = schedule.count(start_number, end_number, line)?;
        let numbers_too_large = || invalid("the segment numbers run past 64 bits");

        if let Some(count) = count {
            if count > limits.max_segments as u64 {
                return Err(DashError::TooManySegments {
                    limit: limits.max_segments,
                });
            }
            if count > 1 && media.is_one_file() {
                return Err(invalid("media gives every segment the same link"));
            }
            start_number
                .checked_add(count)
                .ok_or_else(numbers_too_large)?;
            // The start of the last segment. The runs of a timeline whose
            // length is written are checked where they are read.
            let steps = u128::from(count.saturating_sub(1));
            let last = match &schedule.timing {
                Some(Timing::Duration(duration)) => steps * u128::from(*duration),
                Some(Timing::Timeline(timeline)) => {
                    let steps = u128::from(count.saturating_sub(timeline.counted));
                    let open = timeline.runs.last().filter(|run| run.count.is_none());
                    timeline
                        .highest_number
                        .unwrap_or(0)
                        .checked_add(count)
                        .ok_or_else(numbers_too_large)?;
                    open.map_or(0, |run| {
                        steps.saturating_sub(1) * u128::from(run.duration) + u128::from(run.start)
                    })
                }
                None => 0,
            };
            if last > u128::from(u64::MAX) {
                return Err(too_long());
            }
        }
        if media.uses_time() {
            match &schedule.timing {
                None => return Err(invalid("$Time$ without a duration or a SegmentTimeline")),
                // With an offset it is not settled whether the time counts
                // from the period or from the media's own start.
                Some(Timing::Duration(_)) if schedule.offset != 0 => {
                    return Err(invalid(
                        "$Time$ with a presentationTimeOffset needs a SegmentTimeline",
                    ));
                }
                Some(_) => {}
            }
        }

        let mut template = Self {
            initialization,
            start_number,
            timescale: schedule.timescale,
            presentation_time_offset: schedule.offset,
            line,
            links,
            media,
            schedule,
            has_end_number: end_number.is_some(),
            count,
        };
        let first = Clock::new(&template.schedule, 1).next();
        let number = first.as_ref().and_then(|tick| tick.number);
        let first = template.link(
            number.unwrap_or(start_number),
            first.map_or(0, |tick| tick.media_time),
        )?;
        // One segment that is the whole file holds the section. Among
        // several it is an error in the list of them.
        if count == Some(1) {
            let section = template.initialization.take();
            template.initialization =
                section.filter(|section| section.overlaps(&first, None).is_none());
        }
        Ok(template)
    }

    fn link(&self, number: u64, time: u64) -> Result<Url, DashError> {
        let link = self.media.fill(number, time);
        self.links.file(&link, self.line, "SegmentTemplate")
    }

    /// True when the segments are numbered and how many there are was worked
    /// out from the length of the period and one fixed segment duration. If
    /// the manifest rounds that length up, or the encoder cut a little longer
    /// segments, the last one listed may not exist.
    pub fn last_may_be_missing(&self) -> bool {
        matches!(self.schedule.timing, Some(Timing::Duration(_)))
            && !self.has_end_number
            && !self.media.uses_time()
    }
}

/// How the segments of a list or a template lie in time.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Schedule {
    /// Never 0.
    pub(crate) timescale: u64,
    /// `presentationTimeOffset`
    pub(crate) offset: u64,
    pub(crate) timing: Option<Timing>,
    /// How long the period is.
    pub(crate) period: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Timing {
    /// All segments have the same length, in ticks. Never 0.
    Duration(u64),
    Timeline(Arc<Timeline>),
}

/// A `SegmentTimeline`, kept as runs of equal segments the way it is
/// written. A run of a million costs what a run of one does.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Timeline {
    pub(crate) runs: Vec<Run>,
    /// The segments in all runs but an open one.
    pub(crate) counted: u64,
    /// The highest `n` of any run. `None` when no run has one.
    pub(crate) highest_number: Option<u64>,
}

/// One `S`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Run {
    /// When its first segment starts, on the media's own clock.
    pub(crate) start: u64,
    /// How long each segment is. 0 only for a single segment.
    pub(crate) duration: u64,
    /// `None` when it goes on to the end of the period. Only the last run
    /// of a timeline may.
    pub(crate) count: Option<u64>,
    /// `n`: the number of its first segment, where that does not simply
    /// follow from the run before.
    pub(crate) number: Option<u64>,
}

impl Schedule {
    /// How many segments a template has. `None` when that depends on the end
    /// of the period and it has none.
    fn count(
        &self,
        start_number: u64,
        end_number: Option<u64>,
        line: usize,
    ) -> Result<Option<u64>, DashError> {
        let small = |count: u128| u64::try_from(count).unwrap_or(u64::MAX);
        let mut renumbered = false;
        let by_time = match &self.timing {
            // One segment for the whole period, unless there is an end
            // number.
            None if end_number.is_some() => None,
            None => Some(1),
            Some(Timing::Duration(duration)) => self
                .period_ticks(line)?
                .map(|ticks| small(ticks.div_ceil(u128::from(*duration)))),
            Some(Timing::Timeline(timeline)) => {
                renumbered = timeline.highest_number.is_some();
                match timeline.runs.last() {
                    Some(run) if run.count.is_none() => self.period_ticks(line)?.map(|ticks| {
                        let end = ticks + u128::from(self.offset);
                        let left = end.saturating_sub(u128::from(run.start));
                        let open = left.div_ceil(u128::from(run.duration));
                        timeline.counted.saturating_add(small(open))
                    }),
                    _ => Some(timeline.counted),
                }
            }
        };
        let by_number = end_number.filter(|_| !renumbered).map(|end| {
            end.checked_sub(start_number)
                .map_or(0, |more| more.saturating_add(1))
        });
        Ok(match (by_time, by_number) {
            (Some(time), Some(number)) => Some(time.min(number)),
            (time, number) => time.or(number),
        })
    }

    /// The length of the period in ticks, rounded up.
    fn period_ticks(&self, line: usize) -> Result<Option<u128>, DashError> {
        const NANOS: u128 = 1_000_000_000;
        let Some(period) = self.period else {
            return Ok(None);
        };
        // In whole numbers: with floats, 10 segments of 2.002 seconds may
        // come out as 10.000000000000002 and be counted as 11.
        period
            .as_nanos()
            .checked_mul(u128::from(self.timescale))
            // Leaves room to add an offset.
            .filter(|ticks| *ticks < u128::MAX / 2)
            .map(|ticks| Some(ticks.div_ceil(NANOS)))
            .ok_or(DashError::InvalidElement {
                line,
                element: "SegmentTemplate",
                reason: "the times run past 64 bits",
            })
    }

    fn seconds(&self, ticks: f64) -> f64 {
        ticks / self.timescale as f64
    }
}

/// When one segment plays.
struct Tick {
    /// The start on the media's own clock, for `$Time$`.
    media_time: u64,
    start: f64,
    duration: Option<f64>,
    number: Option<u64>,
}

/// Gives the time of one segment after the other.
#[derive(Debug, Clone)]
struct Clock<'a> {
    schedule: &'a Schedule,
    /// How many segments there are.
    total: u64,
    index: u64,
    run: usize,
    in_run: u64,
}

impl<'a> Clock<'a> {
    fn new(schedule: &'a Schedule, total: u64) -> Self {
        Self {
            schedule,
            total,
            index: 0,
            run: 0,
            in_run: 0,
        }
    }

    /// `None` when the manifest does not say when the segment plays.
    fn next(&mut self) -> Option<Tick> {
        let schedule = self.schedule;
        let index = self.index;
        self.index += 1;
        match schedule.timing.as_ref() {
            // A single segment fills the period.
            None => (self.total == 1).then_some(())?,
            Some(Timing::Duration(duration)) => {
                let start = u128::from(index) * u128::from(*duration);
                return Some(Tick {
                    media_time: u64::try_from(start).unwrap_or(u64::MAX),
                    start: schedule.seconds(start as f64),
                    duration: Some(schedule.seconds(*duration as f64)),
                    number: None,
                });
            }
            Some(Timing::Timeline(timeline)) => {
                let mut run = timeline.runs.get(self.run)?;
                while run.count.is_some_and(|count| self.in_run >= count) {
                    self.run += 1;
                    self.in_run = 0;
                    run = timeline.runs.get(self.run)?;
                }
                let media_time = run
                    .start
                    .saturating_add(self.in_run.saturating_mul(run.duration));
                let start = i128::from(media_time) - i128::from(schedule.offset);
                let number = run.number.filter(|_| self.in_run == 0);
                self.in_run += 1;
                return Some(Tick {
                    media_time,
                    start: schedule.seconds(start as f64),
                    duration: Some(schedule.seconds(run.duration as f64)),
                    number,
                });
            }
        }
        Some(Tick {
            media_time: 0,
            start: 0.0,
            duration: schedule.period.map(|period| period.as_secs_f64()),
            number: None,
        })
    }
}

/// One piece of a stream.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Segment {
    /// Its number: what a template writes for `$Number$`, and otherwise its
    /// place in the list, counted from the start number.
    pub number: u64,
    /// The file it is in.
    pub url: Url,
    /// The part of the file that is this segment, or `None` for the whole
    /// file.
    pub byte_range: Option<ByteRange>,
    /// When it starts, in seconds from the start of its period. It may lie
    /// before that, or after the period's end: such a segment is listed all
    /// the same. `None` when the manifest does not say.
    pub start: Option<f64>,
    /// How many seconds it lasts, as far as the manifest says. With a fixed
    /// segment duration the last one is usually shorter than this.
    pub duration: Option<f64>,
}

/// The pieces of one stream, in order: see [`Representation::segments`].
///
/// An iterator that makes each link when it is asked for. An item is an
/// error when its link cannot be resolved, is longer than
/// [`Limits::MAX_LINK_BYTES`] or leads back to the manifest, and when it and
/// the initialization section are the same file and not two parts of it. Go
/// through the whole list before the first download to know that none is.
///
/// [`Representation::segments`]: crate::Representation::segments
#[derive(Debug, Clone)]
pub struct Segments<'a> {
    initialization: Option<Resource>,
    left: u64,
    walk: Walk<'a>,
}

#[derive(Debug, Clone)]
enum Walk<'a> {
    File {
        url: &'a Url,
        period: Option<Duration>,
    },
    List {
        list: &'a SegmentList,
        clock: Clock<'a>,
    },
    Template {
        template: &'a SegmentTemplate,
        clock: Clock<'a>,
        /// The next segment's number.
        number: u64,
    },
    Index {
        file: &'a SegmentBase,
        pieces: &'a [IndexReference],
    },
}

impl<'a> Segments<'a> {
    fn whole_file(url: &'a Url, period: Option<Duration>, init: Option<Resource>) -> Self {
        Self {
            initialization: init,
            left: 1,
            walk: Walk::File { url, period },
        }
    }

    /// What to fetch before the first segment. `None` when the segments
    /// need nothing before them, or hold it themselves.
    pub fn initialization(&self) -> Option<&Resource> {
        self.initialization.as_ref()
    }
}

impl Iterator for Segments<'_> {
    type Item = Result<Segment, DashError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        Some(match &mut self.walk {
            Walk::File { url, period } => Ok(Segment {
                number: 1,
                url: url.clone(),
                byte_range: None,
                start: Some(0.0),
                duration: period.map(|period| period.as_secs_f64()),
            }),
            Walk::List { list, clock } => {
                let index = clock.index;
                let tick = clock.next();
                let entry = list.entries.get(index as usize)?;
                let section = self.initialization.as_ref();
                entry.url(&list.links).and_then(|url| {
                    if let Some(reason) = section.and_then(|it| it.overlaps(&url, entry.range)) {
                        return Err(DashError::InvalidElement {
                            line: entry.line,
                            element: "SegmentURL",
                            reason,
                        });
                    }
                    Ok(Segment {
                        number: list.start_number.saturating_add(index),
                        url,
                        byte_range: entry.range,
                        start: tick.as_ref().map(|tick| tick.start),
                        duration: tick.as_ref().and_then(|tick| tick.duration),
                    })
                })
            }
            Walk::Template {
                template,
                clock,
                number,
            } => {
                let tick = clock.next();
                let this = tick.as_ref().and_then(|tick| tick.number);
                let this = this.unwrap_or(*number);
                *number = this.saturating_add(1);
                let time = tick.as_ref().map_or(0, |tick| tick.media_time);
                let section = self.initialization.as_ref();
                template.link(this, time).and_then(|url| {
                    if let Some(reason) = section.and_then(|it| it.overlaps(&url, None)) {
                        return Err(DashError::InvalidElement {
                            line: template.line,
                            element: "SegmentTemplate",
                            reason,
                        });
                    }
                    Ok(Segment {
                        number: this,
                        url,
                        byte_range: None,
                        start: tick.as_ref().map(|tick| tick.start),
                        duration: tick.as_ref().and_then(|tick| tick.duration),
                    })
                })
            }
            Walk::Index { file, pieces } => {
                let index = pieces.len() as u64 - self.left - 1;
                let piece = pieces.get(index as usize)?;
                let offset = file.presentation_time_offset as f64 / file.timescale as f64;
                Ok(Segment {
                    number: index + 1,
                    url: file.url.clone(),
                    byte_range: Some(piece.range),
                    start: Some(piece.start - offset),
                    duration: Some(piece.duration),
                })
            }
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = usize::try_from(self.left).unwrap_or(usize::MAX);
        (left, Some(left))
    }
}

impl ExactSizeIterator for Segments<'_> {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_ranges_include_their_last_byte() {
        let range = ByteRange::from_text("862-1389").unwrap();
        assert_eq!((range.offset, range.length, range.end()), (862, 528, 1390));
        let one = ByteRange::from_text("0-0").unwrap();
        assert_eq!((one.offset, one.length), (0, 1));
        assert_eq!(ByteRange::from_text(" 5 - 9 ").unwrap().length, 5);
    }

    #[test]
    fn what_is_no_byte_range() {
        for text in [
            "",
            "-",
            "5",
            "5-",
            "-5",
            "9-5",
            "a-b",
            "0-1,3-4",
            "+0-5",
            "0--5",
            "0-18446744073709551615",
            "0-18446744073709551616",
        ] {
            assert_eq!(ByteRange::from_text(text), None, "{text:?}");
        }
    }
}
