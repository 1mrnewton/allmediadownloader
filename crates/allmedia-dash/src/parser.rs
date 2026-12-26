//! From the elements of a manifest to its typed form.
//!
//! What an outer element says holds for everything inside it until an inner
//! one says otherwise. So the walk goes from the outside in and carries what
//! applies along: the address, the protection, and how segments are found.

use std::sync::Arc;
use std::time::Duration;

use url::Url;

use crate::Limits;
use crate::addressing::{
    Addressing, ByteRange, Links, ListEntry, Resource, Run, Schedule, SegmentBase, SegmentList,
    SegmentTemplate, SingleFile, TemplateParts, Timeline, Timing, join, whole,
};
use crate::duration;
use crate::error::{DashError, Refusal};
use crate::manifest::{AdaptationSet, ContentType, FrameRate, Manifest, Period, Representation};
use crate::protection::{self, DrmSystem, Protection};
use crate::room::{self, Room};
use crate::template::{Place, Template};
use crate::xml::{self, Document, Node};

/// The link that stands for "nothing at all" in an `xlink:href`.
const RESOLVE_TO_ZERO: &str = "urn:mpeg:dash:resolve-to-zero:2013";
/// The longest a descriptive value may be to be kept.
const MAX_DESCRIPTION_BYTES: usize = 1024;
/// The most entries a `codecs` list may have to be kept. Each is a string of
/// its own in every representation, and a file holds two or three.
const MAX_CODECS: usize = 16;
const ROLE_SCHEME: &str = "urn:mpeg:dash:role:2011";
const TRICK_MODE_SCHEME: &str = "http://dashif.org/guidelines/trickmode";

pub(crate) fn protection(text: &str, limits: &Limits) -> Result<Protection, DashError> {
    let document = xml::read(text, "MPD", &mut Room::new(limits, text)?)?;
    Ok(protection::anywhere_in(&document))
}

pub(crate) fn parse(text: &str, address: &Url, limits: &Limits) -> Result<Manifest, Refusal> {
    let mut room = Room::new(limits, text)?;
    let document = xml::read(text, "MPD", &mut room)?;
    manifest(&document, address, room).map_err(|error| Refusal {
        error,
        protection: protection::anywhere_in(&document),
    })
}

fn manifest(document: &Document<'_>, address: &Url, room: Room<'_>) -> Result<Manifest, DashError> {
    let mut parser = Parser { room, entries: 0 };
    let root = document.root();
    let live = root
        .attribute("type")
        .is_some_and(|kind| kind.eq_ignore_ascii_case("dynamic"));
    let total = fixed_duration(root, "MPD", "mediaPresentationDuration")?;

    // Counted here, where they are first listed: there may be as many as
    // elements.
    let mut nodes = Vec::new();
    for node in root.all("Period") {
        if !is_linked(node, "Period")? {
            parser.count_entry()?;
            parser.room.push(&mut nodes, node)?;
        }
    }
    if nodes.is_empty() {
        return Err(DashError::Empty);
    }

    let manifest = Arc::new(address.clone());
    let outer = Outer {
        base: Base {
            links: Links {
                base: Arc::clone(&manifest),
                manifest,
            },
            is_named: false,
        }
        .inside(root, &mut parser.room)?,
        protection: protection::inside(root),
        segments: None,
        period: None,
    };
    parser.room.take(nodes.len() * size_of::<Span>())?;
    let times = period_times(&nodes, live, total)?;
    let mut outer_protection = outer.protection.clone();
    let mut periods = Vec::new();
    for (node, (start, duration)) in nodes.into_iter().zip(times) {
        let (period, own) = parser.period(node, start, duration, &outer)?;
        outer_protection = outer_protection.or(own);
        parser.room.push(&mut periods, period)?;
    }

    let loose = |name| root.attribute(name).and_then(duration::parse);
    Ok(Manifest {
        live,
        duration: total,
        minimum_update_period: loose("minimumUpdatePeriod"),
        time_shift_buffer_depth: loose("timeShiftBufferDepth"),
        availability_start_time: parser
            .room
            .copy(described(root.attribute("availabilityStartTime")))?,
        periods,
        outer_protection,
    })
}

/// The start and the duration of a period, as far as they are known.
type Span = (Option<Duration>, Option<Duration>);

/// When each period starts and how long it is, as far as that is known.
fn period_times(
    periods: &[Node<'_, '_>],
    live: bool,
    total: Option<Duration>,
) -> Result<Vec<Span>, DashError> {
    let mut times = Vec::with_capacity(periods.len());
    // Where the period before ends. The first one of a recording starts at
    // 0; one of a live stream that has no start is only announced.
    let mut follows = (!live).then_some(Duration::ZERO);
    for node in periods {
        let start = fixed_duration(*node, "Period", "start")?.or(follows);
        let duration = fixed_duration(*node, "Period", "duration")?;
        follows = start
            .zip(duration)
            .and_then(|(start, duration)| start.checked_add(duration));
        times.push((start, duration));
    }
    // A period without a duration of its own lasts to the start of the next,
    // and the last one to the end of the presentation.
    let mut end = total;
    for (start, duration) in times.iter_mut().rev() {
        *duration = duration.or_else(|| end?.checked_sub((*start)?));
        end = *start;
    }
    Ok(times)
}

struct Parser<'l> {
    room: Room<'l>,
    /// Periods, adaptation sets and representations so far.
    entries: usize,
}

/// What applies to an element from the ones around it.
struct Outer {
    base: Base,
    protection: Protection,
    segments: Option<SegmentInfo>,
    /// The length of the period.
    period: Option<Duration>,
}

impl Outer {
    /// What applies inside `node`: its own word first, then that from
    /// outside.
    fn inside(&self, node: Node<'_, '_>, room: &mut Room<'_>) -> Result<Self, DashError> {
        Ok(Self {
            base: self.base.inside(node, room)?,
            protection: self.protection.clone().or(protection::inside(node)),
            segments: SegmentInfo::inside(node, self.segments.as_ref(), room)?,
            period: self.period,
        })
    }
}

impl Parser<'_> {
    /// Counts a period, an adaptation set or a representation.
    fn count_entry(&mut self) -> Result<(), DashError> {
        self.entries += 1;
        let limit = self.room.limits.max_entries;
        if self.entries > limit {
            return Err(DashError::TooManyEntries { limit });
        }
        Ok(())
    }

    /// A period, and what applies to it as a whole in terms of protection.
    fn period(
        &mut self,
        node: Node<'_, '_>,
        start: Option<Duration>,
        duration: Option<Duration>,
        outer: &Outer,
    ) -> Result<(Period, Protection), DashError> {
        let outer = Outer {
            period: duration,
            ..outer.inside(node, &mut self.room)?
        };
        let mut adaptation_sets = Vec::new();
        for set in node.all("AdaptationSet") {
            if !is_linked(set, "AdaptationSet")? {
                self.count_entry()?;
                let set = self.adaptation_set(set, &outer)?;
                self.room.push(&mut adaptation_sets, set)?;
            }
        }
        let period = Period {
            id: self.room.copy(described(node.attribute("id")))?,
            start,
            duration,
            adaptation_sets,
        };
        self.room.take(protection_bytes(&outer.protection))?;
        Ok((period, outer.protection))
    }

    fn adaptation_set(
        &mut self,
        node: Node<'_, '_>,
        outer: &Outer,
    ) -> Result<AdaptationSet, DashError> {
        let outer = outer.inside(node, &mut self.room)?;
        let stated = stated_content_type(node);
        let channels = channels(node);
        let mut representations = Vec::new();
        for representation in node.all("Representation") {
            self.count_entry()?;
            let representation =
                self.representation(representation, node, &outer, stated.as_ref(), channels)?;
            self.room.push(&mut representations, representation)?;
        }

        let mut roles = Vec::new();
        for role in node.all("Role") {
            if has_scheme(role, ROLE_SCHEME)
                && let Some(role) = self.room.copy(described(role.attribute("value")))?
            {
                self.room.push(&mut roles, role)?;
            }
        }
        let property = |node: Node<'_, '_>| {
            (node.is("EssentialProperty") || node.is("SupplementalProperty"))
                && has_scheme(node, TRICK_MODE_SCHEME)
        };
        // As long as the whole text, if it likes.
        let mut labels = node.all("Label").map(|label| label.text());
        let label = labels.find(|text| !text.is_empty());
        let set = AdaptationSet {
            id: self.room.copy(described(node.attribute("id")))?,
            content_type: stated
                .or_else(|| content_type(node.attribute("mimeType"), node.attribute("codecs")))
                .or_else(|| representations.first()?.content_type.clone()),
            language: self.room.copy(described(node.attribute("lang")))?,
            roles,
            label: self.room.copy(label.as_deref())?,
            trick_mode: node.children().any(property),
            representations,
            own_protection: outer.protection,
        };
        let kind = set.content_type.as_ref().map_or(0, content_type_bytes);
        self.room
            .take(kind + protection_bytes(&set.own_protection))?;
        Ok(set)
    }

    fn representation(
        &mut self,
        node: Node<'_, '_>,
        set: Node<'_, '_>,
        outer: &Outer,
        stated: Option<&ContentType>,
        set_channels: Option<u32>,
    ) -> Result<Representation, DashError> {
        let outer = outer.inside(node, &mut self.room)?;
        // What the set says is read again for every encoding in it.
        let inherited = |name| node.attribute(name).or_else(|| set.attribute(name));
        let short = |name| described(inherited(name));
        let id = node.attribute("id");
        let bandwidth = node.attribute("bandwidth").and_then(whole);
        let mime_type = inherited("mimeType");
        let codecs = inherited("codecs");
        let sub_protection = node
            .all("SubRepresentation")
            .fold(Protection::Clear, |found, part| {
                found.or(protection::inside(part))
            });

        // Not part of DASH: two sites write the size of the file beside its
        // link, each in its own way.
        let content_length = node
            .attribute("FBContentLength")
            .or_else(|| base_link(node)?.foreign_attribute("contentLength"));

        // Split into short words it takes many times what is written.
        let mut depends_on = Vec::new();
        let others = node.attribute("dependencyId").unwrap_or_default();
        for other in others.split_ascii_whitespace() {
            let other = self.room.copy(Some(other))?.unwrap_or_default();
            self.room.push(&mut depends_on, other)?;
        }
        let addressing = self.addressing(node, id, bandwidth, &outer)?;
        self.room.take(addressing.link_bytes())?;
        let representation = Representation {
            id: self.room.copy(id)?,
            bandwidth,
            content_type: stated.cloned().or_else(|| content_type(mime_type, codecs)),
            mime_type: self.room.copy(described(mime_type))?,
            codecs: codec_list(codecs, &mut self.room)?,
            width: number(short("width")),
            height: number(short("height")),
            frame_rate: short("frameRate").and_then(FrameRate::from_text),
            audio_sampling_rate: number(short("audioSamplingRate")),
            channels: channels(node).or(set_channels),
            content_length: content_length.and_then(whole),
            depends_on,
            addressing,
            protection: outer.protection.or(sub_protection),
        };
        let kind = representation.content_type.as_ref();
        let kind = kind.map_or(0, content_type_bytes);
        self.room
            .take(kind + protection_bytes(&representation.protection))?;
        Ok(representation)
    }

    /// Where a representation's bytes are, from everything that applies to
    /// it.
    fn addressing(
        &self,
        node: Node<'_, '_>,
        id: Option<&str>,
        bandwidth: Option<u64>,
        outer: &Outer,
    ) -> Result<Addressing, DashError> {
        let base = &outer.base;
        let period = outer.period;
        let Some(info) = &outer.segments else {
            return Ok(Addressing::SingleFile(SingleFile {
                url: base.file(node.line(), "Representation")?.clone(),
                period,
            }));
        };

        let line = info.line;
        let schedule = Schedule {
            timescale: info.timescale.unwrap_or(1),
            offset: info.presentation_time_offset.unwrap_or(0),
            timing: info.timing.clone(),
            period,
        };
        let start_number = info.start_number.unwrap_or(1);
        let initialization = info
            .initialization
            .as_ref()
            .map(|section| section.resolve(base, id, bandwidth, info.kind.name()))
            .transpose()?;

        Ok(match info.kind {
            Kind::Base => {
                let url = base.file(node.line(), "Representation")?.clone();
                Addressing::SegmentBase(SegmentBase {
                    index_range: info.index_range,
                    // An `Initialization` that names the whole file says
                    // nothing about where in it the section is.
                    initialization: initialization
                        .filter(|section| section.byte_range.is_some() || section.url != url),
                    url,
                    timescale: schedule.timescale,
                    presentation_time_offset: schedule.offset,
                    period,
                })
            }
            Kind::List => {
                let entries = info.entries.clone().unwrap_or_default();
                if let Some(line) = entries.needs_base {
                    base.file(line, "SegmentURL")?;
                }
                let entries = entries.list;
                // The first is looked at here, to refuse the common mistake
                // at once, and every one when the list is gone through: a
                // set may share one long list among all its encodings.
                let mut initialization = initialization;
                if let (Some(section), Some(first)) = (&initialization, entries.first())
                    && let Ok(url) = first.url(&base.links)
                    && let Some(reason) = section.overlaps(&url, first.range)
                {
                    if entries.len() > 1 || first.range.is_some() {
                        return Err(DashError::InvalidElement {
                            line,
                            element: "SegmentList",
                            reason,
                        });
                    }
                    // One segment that is the whole file holds the section.
                    initialization = None;
                }
                start_number.checked_add(entries.len() as u64).ok_or(
                    DashError::InvalidElement {
                        line,
                        element: "SegmentList",
                        reason: "the segment numbers run past 64 bits",
                    },
                )?;
                Addressing::SegmentList(SegmentList {
                    initialization,
                    start_number,
                    links: base.links.clone(),
                    entries,
                    schedule,
                })
            }
            Kind::Template => {
                let media = info.media.as_ref().ok_or(DashError::InvalidElement {
                    line,
                    element: "SegmentTemplate",
                    reason: "media is missing",
                })?;
                let parts = TemplateParts {
                    line,
                    links: base.links.clone(),
                    media: Template::new(&media.text, id, bandwidth, Place { line: media.line })?,
                    initialization,
                    start_number,
                    end_number: info.end_number,
                    schedule,
                };
                Addressing::SegmentTemplate(SegmentTemplate::new(parts, self.room.limits)?)
            }
        })
    }
}

/// The address links are resolved against.
#[derive(Debug, Clone)]
struct Base {
    links: Links,
    /// Whether a `BaseURL` led here.
    is_named: bool,
}

impl Base {
    /// The address inside `node`.
    fn inside(&self, node: Node<'_, '_>, room: &mut Room<'_>) -> Result<Self, DashError> {
        let Some(link) = base_link(node) else {
            return Ok(self.clone());
        };
        let base = join(&self.links.base, &link.text(), link.line())?;
        room.take(size_of::<Url>())?;
        room.grown(base.as_str().len())?;
        Ok(Self {
            links: Links {
                base: Arc::new(base),
                manifest: Arc::clone(&self.links.manifest),
            },
            is_named: true,
        })
    }

    /// The address as that of a media file. The manifest is none: its server
    /// answers, and the XML would be saved as the media.
    fn file(&self, line: usize, element: &'static str) -> Result<&Url, DashError> {
        let reason = if !self.is_named {
            "no BaseURL and no segments say where the media is"
        } else if self.links.is_manifest(&self.links.base) {
            "BaseURL leads back to the manifest itself"
        } else {
            return Ok(&self.links.base);
        };
        Err(DashError::InvalidElement {
            line,
            element,
            reason,
        })
    }
}

/// The `BaseURL` that counts in `node`. Several side by side are the same
/// files on different servers; the first is used. An empty one names nothing.
fn base_link<'d, 'a>(node: Node<'d, 'a>) -> Option<Node<'d, 'a>> {
    node.all("BaseURL").find(|link| !link.text().is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Base,
    List,
    Template,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Base => "SegmentBase",
            Self::List => "SegmentList",
            Self::Template => "SegmentTemplate",
        }
    }
}

/// What the `SegmentBase`, `SegmentList` or `SegmentTemplate` elements that
/// apply at one place say together. Each value is the innermost one written.
///
/// Texts and lists are shared, so a long list on an adaptation set is not
/// copied for each encoding in it.
#[derive(Debug, Clone)]
struct SegmentInfo {
    kind: Kind,
    line: usize,
    timescale: Option<u64>,
    presentation_time_offset: Option<u64>,
    start_number: Option<u64>,
    end_number: Option<u64>,
    timing: Option<Timing>,
    index_range: Option<ByteRange>,
    initialization: Option<Initialization>,
    media: Option<Text>,
    entries: Option<Entries>,
}

/// The `SegmentURL`s of a list.
#[derive(Debug, Clone, Default)]
struct Entries {
    list: Arc<Vec<ListEntry>>,
    /// The line of the first that has no link of its own and needs a
    /// `BaseURL`.
    needs_base: Option<usize>,
}

/// A text from an attribute, and the line of its element.
#[derive(Debug, Clone)]
struct Text {
    text: Arc<str>,
    line: usize,
}

#[derive(Debug, Clone)]
enum Initialization {
    /// The `initialization` attribute of a template.
    Template(Text),
    /// An `Initialization` element.
    Element {
        source: Option<Text>,
        range: Option<ByteRange>,
        line: usize,
    },
}

impl Initialization {
    fn resolve(
        &self,
        base: &Base,
        id: Option<&str>,
        bandwidth: Option<u64>,
        element: &'static str,
    ) -> Result<Resource, DashError> {
        match self {
            Self::Template(text) => {
                let line = text.line;
                let template = Template::new(&text.text, id, bandwidth, Place { line })?;
                if !template.is_fixed() {
                    return Err(DashError::InvalidElement {
                        line,
                        element,
                        reason: "initialization depends on a segment",
                    });
                }
                Ok(Resource {
                    url: base.links.file(&template.fill(0, 0), line, element)?,
                    byte_range: None,
                })
            }
            Self::Element {
                source,
                range,
                line,
            } => Ok(Resource {
                url: match source {
                    Some(source) => base.links.file(&source.text, *line, "Initialization")?,
                    None => base.file(*line, "Initialization")?.clone(),
                },
                byte_range: *range,
            }),
        }
    }
}

impl SegmentInfo {
    /// What applies inside `node`: its own element, completed with what
    /// applies outside. An element of another kind than the one outside
    /// starts afresh.
    fn inside(
        node: Node<'_, '_>,
        outer: Option<&Self>,
        room: &mut Room<'_>,
    ) -> Result<Option<Self>, DashError> {
        let mut own: Option<Self> = None;
        for child in node.children() {
            let kinds = [Kind::Base, Kind::List, Kind::Template];
            let Some(kind) = kinds.into_iter().find(|kind| child.is(kind.name())) else {
                continue;
            };
            if kind == Kind::List && is_linked(child, "SegmentList")? {
                continue;
            }
            if own.is_some() {
                return Err(DashError::InvalidElement {
                    line: child.line(),
                    element: kind.name(),
                    reason: "a second description of the segments in one place",
                });
            }
            own = Some(Self::read(child, kind, room)?);
        }
        let Some(own) = own else {
            return Ok(outer.cloned());
        };
        let Some(outer) = outer.filter(|outer| outer.kind == own.kind).cloned() else {
            return Ok(Some(own));
        };
        Ok(Some(Self {
            kind: own.kind,
            line: own.line,
            timescale: own.timescale.or(outer.timescale),
            presentation_time_offset: own
                .presentation_time_offset
                .or(outer.presentation_time_offset),
            start_number: own.start_number.or(outer.start_number),
            end_number: own.end_number.or(outer.end_number),
            timing: own.timing.or(outer.timing),
            index_range: own.index_range.or(outer.index_range),
            initialization: own.initialization.or(outer.initialization),
            media: own.media.or(outer.media),
            entries: own.entries.or(outer.entries),
        }))
    }

    fn read(node: Node<'_, '_>, kind: Kind, room: &mut Room<'_>) -> Result<Self, DashError> {
        let line = node.line();
        let invalid = |reason| DashError::InvalidElement {
            line,
            element: kind.name(),
            reason,
        };
        let number = |name, reason| match node.attribute(name) {
            Some(text) => whole(text).map(Some).ok_or_else(|| invalid(reason)),
            None => Ok(None),
        };

        let timescale = number("timescale", "timescale is not a whole number")?;
        if timescale == Some(0) {
            return Err(invalid("timescale is 0"));
        }
        let duration = number("duration", "duration is not a whole number")?;
        if duration == Some(0) {
            return Err(invalid("duration is 0"));
        }
        // Where both are written, the timeline is the more exact.
        let mut timing = duration.map(Timing::Duration);
        if let Some(timeline) = node.first("SegmentTimeline")
            && !is_linked(timeline, "SegmentTimeline")?
        {
            timing = Some(Timing::Timeline(Arc::new(read_timeline(timeline, room)?)));
        }

        let pattern = match kind {
            Kind::Template => shared_text(node, "initialization", room)?,
            _ => None,
        };
        let initialization = match (pattern, node.first("Initialization")) {
            (Some(pattern), _) => Some(Initialization::Template(pattern)),
            (None, Some(section)) => Some(read_initialization(section, kind, room)?),
            (None, None) => None,
        };
        let entries = match kind {
            Kind::List => read_entries(node, room)?,
            _ => None,
        };
        Ok(Self {
            kind,
            line,
            timescale,
            presentation_time_offset: number(
                "presentationTimeOffset",
                "presentationTimeOffset is not a whole number",
            )?,
            start_number: number("startNumber", "startNumber is not a whole number")?,
            end_number: number("endNumber", "endNumber is not a whole number")?,
            timing,
            // Without it the file is fetched whole, which is right as well.
            index_range: node.attribute("indexRange").and_then(ByteRange::from_text),
            initialization,
            media: shared_text(node, "media", room)?,
            entries,
        })
    }
}

/// A link or a link pattern that the encodings inside share.
fn shared_text(
    node: Node<'_, '_>,
    name: &str,
    room: &mut Room<'_>,
) -> Result<Option<Text>, DashError> {
    let Some(text) = node.attribute(name) else {
        return Ok(None);
    };
    Ok(Some(Text {
        text: room.share(text)?,
        line: node.line(),
    }))
}

fn read_initialization(
    node: Node<'_, '_>,
    kind: Kind,
    room: &mut Room<'_>,
) -> Result<Initialization, DashError> {
    let line = node.line();
    let source = shared_text(node, "sourceURL", room)?;
    let range = byte_range(node, "Initialization", "range")?;
    // To the letter it is all of the `BaseURL`: a folder, or the file the
    // segments are parts of. Only in a `SegmentBase` does that do no harm.
    if source.is_none() && range.is_none() && kind != Kind::Base {
        return Err(DashError::InvalidElement {
            line,
            element: "Initialization",
            reason: "neither sourceURL nor range says where it is",
        });
    }
    Ok(Initialization::Element {
        source,
        range,
        line,
    })
}

/// The `SegmentURL`s of a list. `None` when it has none, so that those of
/// the list outside apply.
fn read_entries(node: Node<'_, '_>, room: &mut Room<'_>) -> Result<Option<Entries>, DashError> {
    let limits = room.limits;
    let mut entries = Vec::new();
    for child in node.all("SegmentURL") {
        if entries.len() >= limits.max_segments {
            return Err(DashError::TooManySegments {
                limit: limits.max_segments,
            });
        }
        let media = child.attribute("media");
        if media.is_some_and(|media| media.len() > Limits::MAX_LINK_BYTES) {
            return Err(DashError::LinkTooLong { line: child.line() });
        }
        let entry = ListEntry {
            line: child.line(),
            media: room.copy(media)?.map(String::into_boxed_str),
            range: byte_range(child, "SegmentURL", "mediaRange")?,
        };
        room.push(&mut entries, entry)?;
    }
    let nameless = |entry: &&ListEntry| entry.media.is_none() && entry.range.is_none();
    if entries.len() > 1
        && let Some(entry) = entries.iter().find(nameless)
    {
        return Err(DashError::InvalidElement {
            line: entry.line,
            element: "SegmentURL",
            reason: "neither media nor mediaRange says which segment it is",
        });
    }
    let on_base = entries.iter().find(|entry| entry.media.is_none());
    let needs_base = on_base.map(|entry| entry.line);
    Ok((!entries.is_empty()).then(|| Entries {
        needs_base,
        list: Arc::new(entries),
    }))
}

fn read_timeline(node: Node<'_, '_>, room: &mut Room<'_>) -> Result<Timeline, DashError> {
    let limits = room.limits;
    let mut timeline = Timeline::default();
    let mut time = 0_u64;
    let mut nodes = node.all("S").peekable();
    while let Some(node) = nodes.next() {
        let invalid = |reason| DashError::InvalidElement {
            line: node.line(),
            element: "S",
            reason,
        };
        let too_long = || invalid("the times run past 64 bits");
        let number = |node: Node<'_, '_>, name, reason| match node.attribute(name) {
            Some(text) => whole(text).map(Some).ok_or_else(|| invalid(reason)),
            None => Ok(None),
        };

        let start = number(node, "t", "t is not a whole number")?.unwrap_or(time);
        let duration =
            number(node, "d", "d is not a whole number")?.ok_or_else(|| invalid("d is missing"))?;
        let repeat = node.attribute("r").unwrap_or("0");
        let count = if repeat
            .strip_prefix('-')
            .and_then(whole)
            .is_some_and(|r| r > 0)
        {
            // Any negative number: up to the next `S`, or the end of the
            // period for the last one.
            match nodes.peek() {
                None => None,
                Some(next) => {
                    let until = number(*next, "t", "t is not a whole number")?
                        .ok_or_else(|| invalid("r is negative and the next S has no t"))?;
                    let gap = until.checked_sub(start).filter(|gap| *gap > 0);
                    let gap = gap.ok_or_else(|| {
                        invalid("r is negative and the next S does not start later")
                    })?;
                    Some(gap.div_ceil(duration.max(1)))
                }
            }
        } else {
            let repeat = whole(repeat).ok_or_else(|| invalid("r is not a whole number"))?;
            Some(repeat.saturating_add(1))
        };
        if duration == 0 && count != Some(1) {
            return Err(invalid("d is 0 and the segment repeats"));
        }

        if let Some(count) = count {
            timeline.counted = timeline.counted.saturating_add(count);
            if timeline.counted > limits.max_segments as u64 {
                return Err(DashError::TooManySegments {
                    limit: limits.max_segments,
                });
            }
            time = count
                .checked_mul(duration)
                .and_then(|length| start.checked_add(length))
                .ok_or_else(too_long)?;
        }
        let first_number = number(node, "n", "n is not a whole number")?;
        timeline.highest_number = timeline.highest_number.max(first_number);
        let run = Run {
            start,
            duration,
            count,
            number: first_number,
        };
        room.push(&mut timeline.runs, run)?;
    }
    Ok(timeline)
}

/// Whether an element stands for one in another document. The one such link
/// that is allowed stands for nothing, and the element is left out.
fn is_linked(node: Node<'_, '_>, element: &'static str) -> Result<bool, DashError> {
    match node.foreign_attribute("href") {
        None => Ok(false),
        Some(link) if link.eq_ignore_ascii_case(RESOLVE_TO_ZERO) => Ok(true),
        Some(_) => Err(DashError::XlinkNotSupported {
            line: node.line(),
            element,
        }),
    }
}

fn byte_range(
    node: Node<'_, '_>,
    element: &'static str,
    name: &'static str,
) -> Result<Option<ByteRange>, DashError> {
    let Some(text) = node.attribute(name) else {
        return Ok(None);
    };
    let range = ByteRange::from_text(text).ok_or(DashError::InvalidElement {
        line: node.line(),
        element,
        reason: "the byte range is not first-last",
    })?;
    Ok(Some(range))
}

/// A duration that the number of segments may depend on.
fn fixed_duration(
    node: Node<'_, '_>,
    element: &'static str,
    name: &'static str,
) -> Result<Option<Duration>, DashError> {
    let Some(text) = node.attribute(name) else {
        return Ok(None);
    };
    let duration = duration::parse(text).ok_or(DashError::InvalidElement {
        line: node.line(),
        element,
        reason: "a time that is not a fixed ISO 8601 duration",
    })?;
    Ok(Some(duration))
}

/// What the text that a protection has beside its name takes.
fn protection_bytes(protection: &Protection) -> usize {
    match protection {
        Protection::Drm(DrmSystem::Other(name)) => room::ALLOCATION + name.len(),
        _ => 0,
    }
}

/// What the text that a content type has beside its name takes.
fn content_type_bytes(kind: &ContentType) -> usize {
    match kind {
        ContentType::Other(name) => room::ALLOCATION + name.len(),
        _ => 0,
    }
}

/// A descriptive text. What an adaptation set says is copied to each of its
/// representations, so one that is far too long to mean anything is dropped.
fn described(text: Option<&str>) -> Option<&str> {
    text.filter(|text| text.len() <= MAX_DESCRIPTION_BYTES)
}

fn number(text: Option<&str>) -> Option<u32> {
    whole(text?)?.try_into().ok()
}

fn has_scheme(node: Node<'_, '_>, scheme: &str) -> bool {
    node.attribute("schemeIdUri")
        .is_some_and(|written| written.eq_ignore_ascii_case(scheme))
}

/// The entries of a `codecs` attribute. A list that is far too long to mean
/// anything is dropped.
fn codec_list(text: Option<&str>, room: &mut Room<'_>) -> Result<Vec<String>, DashError> {
    let codecs = described(text).unwrap_or_default().split(',');
    let codecs = codecs.map(str::trim).filter(|codec| !codec.is_empty());
    let mut list = Vec::new();
    if codecs.clone().count() <= MAX_CODECS {
        for codec in codecs {
            let codec = room.copy(Some(codec))?.unwrap_or_default();
            room.push(&mut list, codec)?;
        }
    }
    Ok(list)
}

/// What the set itself calls its content.
fn stated_content_type(set: Node<'_, '_>) -> Option<ContentType> {
    let mut components = set.all("ContentComponent");
    let component = components.next().filter(|_| components.next().is_none());
    set.attribute("contentType")
        .or_else(|| component?.attribute("contentType"))
        .filter(|text| text.len() <= MAX_DESCRIPTION_BYTES)
        .map(ContentType::from_text)
}

/// What a MIME type and codecs say about the content.
fn content_type(mime_type: Option<&str>, codecs: Option<&str>) -> Option<ContentType> {
    let mime_type = mime_type.filter(|text| text.len() <= MAX_DESCRIPTION_BYTES)?;
    let mime_type = mime_type.to_ascii_lowercase();
    let (top, sub) = mime_type.split_once('/')?;
    if top != "application" {
        return Some(ContentType::from_text(top));
    }
    let codecs = codecs.unwrap_or_default().to_ascii_lowercase();
    let is_text = ["stpp", "wvtt"]
        .iter()
        .any(|codec| codecs.starts_with(codec))
        || sub.contains("ttml")
        || sub.ends_with("vtt");
    Some(if is_text {
        ContentType::Text
    } else {
        ContentType::Other(mime_type)
    })
}

/// The number of audio channels, from the first configuration directly
/// inside `node` that is in a scheme known here.
fn channels(node: Node<'_, '_>) -> Option<u32> {
    node.all("AudioChannelConfiguration").find_map(|element| {
        let value = element.attribute("value")?;
        let scheme = element.attribute("schemeIdUri")?.to_ascii_lowercase();
        match scheme.as_str() {
            "urn:mpeg:dash:23003:3:audio_channel_configuration:2011"
            | "tag:dts.com,2014:dash:audio_channel_configuration:2012"
            | "urn:dts:dash:audio_channel_configuration:2012" => number(Some(value)),
            "urn:mpeg:mpegb:cicp:channelconfiguration" => cicp_channels(whole(value)?),
            "tag:dolby.com,2014:dash:audio_channel_configuration:2011"
            | "urn:dolby:dash:audio_channel_configuration:2011" => dolby_channels(value),
            _ => None,
        }
        .filter(|channels| *channels > 0)
    })
}

/// The channels of a layout number (ISO/IEC 23091-3).
fn cicp_channels(layout: u64) -> Option<u32> {
    const CHANNELS: [u32; 21] = [
        0, 1, 2, 3, 4, 5, 6, 8, 2, 3, 4, 7, 8, 24, 8, 12, 10, 12, 14, 12, 14,
    ];
    CHANNELS.get(usize::try_from(layout).ok()?).copied()
}

/// The channels of a Dolby speaker mask: 16 bits as four hexadecimal digits,
/// some of them standing for a pair of speakers.
fn dolby_channels(mask: &str) -> Option<u32> {
    const PAIRS: u16 = 0x0674;
    if mask.len() != 4 || !mask.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mask = u16::from_str_radix(mask, 16).ok()?;
    Some(mask.count_ones() + (mask & PAIRS).count_ones())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The timeline or the list that each encoding of the first set has, by
    /// its place in memory.
    fn places(description: &str, encodings: &str) -> Vec<*const ()> {
        let text = format!(
            "<MPD><Period><AdaptationSet>{description}{encodings}</AdaptationSet></Period></MPD>"
        );
        let address = Url::parse("https://media.example/m.mpd").unwrap();
        let manifest = parse(&text, &address, &Limits::default()).unwrap();
        let encodings = &manifest.periods[0].adaptation_sets[0].representations;
        let place = |encoding: &Representation| match &encoding.addressing {
            Addressing::SegmentList(list) => Arc::as_ptr(&list.entries).cast(),
            Addressing::SegmentTemplate(template) => match &template.schedule.timing {
                Some(Timing::Timeline(timeline)) => Arc::as_ptr(timeline).cast(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        };
        encodings.iter().map(place).collect()
    }

    /// A timeline or a list on a set may have 100 000 entries, and the set
    /// 10 000 encodings. There is one of it for all of them, also when they
    /// add something of their own.
    #[test]
    fn encodings_share_the_timeline_or_the_list_of_their_set() {
        let timeline = "<SegmentTemplate media='$Time$'><SegmentTimeline><S d='1'/><S d='2'/>\
            </SegmentTimeline></SegmentTemplate>";
        let list = "<SegmentList duration='1'><SegmentURL media='a'/><SegmentURL media='b'/>\
            </SegmentList>";
        for (description, own) in [
            (timeline, "<SegmentTemplate timescale='7'/>"),
            (list, "<SegmentList timescale='7'/>"),
        ] {
            let encodings = format!(
                "<Representation id='a'/><Representation id='b'/>\
                 <Representation id='c'>{own}</Representation>\
                 <Representation id='d'>{own}</Representation>"
            );
            let places = places(description, &encodings);
            assert_eq!(places, [places[0]; 4], "{description}");
        }
        // One with a timeline of its own has that.
        let own = format!("<Representation/><Representation>{timeline}</Representation>");
        let places = places(timeline, &own);
        assert_ne!(places[0], places[1]);
    }

    #[test]
    fn dolby_masks_count_pairs_twice() {
        for (mask, channels) in [
            ("4000", 1),
            ("A000", 2),
            ("F801", 6),
            ("f801", 6),
            ("FA01", 8),
        ] {
            assert_eq!(dolby_channels(mask), Some(channels), "{mask}");
        }
        for mask in ["", "F80", "0F801", "+801", "G801"] {
            assert_eq!(dolby_channels(mask), None, "{mask:?}");
        }
    }

    #[test]
    fn content_types() {
        let kind = |mime, codecs| content_type(Some(mime), codecs);
        assert_eq!(kind("video/mp4", None), Some(ContentType::Video));
        assert_eq!(kind("Audio/webm", None), Some(ContentType::Audio));
        assert_eq!(kind("text/vtt", None), Some(ContentType::Text));
        assert_eq!(kind("image/jpeg", None), Some(ContentType::Image));
        assert_eq!(
            kind("application/mp4", Some("stpp.ttml.im1t")),
            Some(ContentType::Text)
        );
        assert_eq!(kind("application/ttml+xml", None), Some(ContentType::Text));
        assert_eq!(
            kind("application/mp4", None),
            Some(ContentType::Other("application/mp4".to_owned()))
        );
        assert_eq!(content_type(None, Some("avc1")), None);
    }
}
