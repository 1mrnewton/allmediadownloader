//! A DASH manifest parser: the text of an MPD in, typed data out.
//!
//! Written from ISO/IEC 23009-1. This crate does no I/O and has no async
//! code: the caller fetches the manifest and hands over its text and the URL
//! it came from. Every link in the result is resolved against that URL and
//! the `BaseURL`s in the manifest.
//!
//! ```
//! use allmedia_dash::{Url, parse};
//!
//! let text = r#"<MPD type="static" mediaPresentationDuration="PT10S">
//!   <Period>
//!     <AdaptationSet mimeType="video/mp4">
//!       <SegmentTemplate timescale="1000" duration="4000"
//!         initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/$Number%03d$.m4s"/>
//!       <Representation id="720p" bandwidth="2500000" width="1280" height="720" codecs="avc1.64001f"/>
//!     </AdaptationSet>
//!   </Period>
//! </MPD>"#;
//! let manifest = parse(text, &Url::parse("https://media.example/show/manifest.mpd")?)?;
//!
//! let quality = &manifest.periods[0].adaptation_sets[0].representations[0];
//! assert_eq!(quality.height, Some(720));
//!
//! let segments = quality.segments()?;
//! let init = segments.initialization().ok_or("no initialization section")?;
//! assert_eq!(init.url.as_str(), "https://media.example/show/720p/init.mp4");
//! let segments = segments.collect::<Result<Vec<_>, _>>()?;
//! assert_eq!(segments.len(), 3);
//! assert_eq!(segments[2].url.as_str(), "https://media.example/show/720p/003.m4s");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # What is refused, and what is let through
//!
//! Real manifests are sloppy, so the parser is strict only where a mistake
//! would end in wrong bytes on disk. This is every refusal of [`parse`]:
//!
//! - **Not a manifest**: no `MPD` element at the root; no `Period`.
//! - **XML**: tags that do not match or do not end; an attribute without a
//!   value in quotes, written twice, or with a `<` in it; an entity that is
//!   not one of the five named ones or a character number; a `DOCTYPE` or
//!   another declaration.
//! - **`xlink:href`** on a `Period`, `AdaptationSet`, `SegmentList` or
//!   `SegmentTimeline`: the element is in another document. (The one link
//!   that stands for nothing, `urn:mpeg:dash:resolve-to-zero:2013`, is
//!   followed: the element is left out.)
//! - **Times**: a `mediaPresentationDuration`, or a `start` or `duration` of
//!   a `Period`, that is not an ISO 8601 duration, or counts years or
//!   months.
//! - **Links**: a `BaseURL`, an initialization section or a template's first
//!   segment that cannot be resolved; a link longer than
//!   [`Limits::MAX_LINK_BYTES`]; an initialization section or a template's
//!   first segment whose link leads back to the manifest itself.
//! - **No place**: a representation, a `SegmentURL` or an `Initialization`
//!   that has neither a link of its own nor a `BaseURL` anywhere above it,
//!   or whose `BaseURL` leads back to the manifest itself.
//! - **Segments in general**: two of `SegmentBase`, `SegmentList` and
//!   `SegmentTemplate` in one element; a `timescale`, `duration`,
//!   `startNumber`, `endNumber` or `presentationTimeOffset` that is not a
//!   whole number; a `timescale` or `duration` of 0; times and numbers that
//!   run past 64 bits.
//! - **`Initialization` and `SegmentURL`**: a byte range that is not
//!   `first-last`; a `SegmentURL` with neither `media` nor `mediaRange`
//!   among others; outside a `SegmentBase`, an `Initialization` with neither
//!   `sourceURL` nor `range`, or one that is the whole file the first segment
//!   of a `SegmentList` is a part of, or the other way round. (A list of one
//!   segment that is the whole file is let through: the file holds the
//!   section, which is then not listed beside it. The same goes for a
//!   template with one segment. In a longer template such a segment is an
//!   error in the list.)
//! - **`SegmentTemplate`**: no `media`; a placeholder that is not known, has
//!   no partner `$`, or a format other than `%0Nd` with 32 digits at most;
//!   `$RepresentationID$` or `$Bandwidth$` where the representation has none;
//!   `$Number$` or `$Time$` in `initialization`; the same link for several
//!   segments, or links that differ only after a `#`; `$Time$` with no times,
//!   or with a fixed duration and a `presentationTimeOffset`.
//! - **`SegmentTimeline`**: an `S` without `d`; a `t`, `d`, `r` or `n` that
//!   is not a whole number; a `d` of 0 that repeats; a negative `r` when the
//!   next `S` has no `t` or does not start later.
//! - **Size**: more than [`Limits::max_segments`] segments in one
//!   representation; more than [`Limits::max_entries`] periods, adaptation
//!   sets and representations together; text, links and everything else that
//!   is kept coming to more than [`Limits::max_resolved_bytes`]; more
//!   elements, more attributes, deeper nesting or longer attributes than
//!   [`Limits`] allows; an attribute whose name, or the space around its `=`,
//!   is longer than [`Limits::MAX_NAME_BYTES`].
//!
//! [`Representation::segments`] adds one: a list that goes on to the end of a
//! period with no known end. An item of the list is an error when its link
//! cannot be resolved, is too long or leads back to the manifest, and when
//! the segment and the initialization section are the same file and not two
//! parts of it.
//!
//! Everything else is let through:
//!
//! - **Read as if it were right**: a byte-order mark; any namespace prefix,
//!   or none; a bare `&` in a link; elements and attributes this crate does
//!   not know; anything after the end of the `MPD` element.
//! - **Read as absent**: descriptive values that are missing or malformed (a
//!   `bandwidth` that is not a number) or far too long to mean anything
//!   (more than 1024 bytes, more than 16 codecs); an empty `BaseURL`; an
//!   `indexRange` that cannot be read: the file is then fetched whole.
//! - **The first of several**: `BaseURL`s side by side, which are the same
//!   files on other servers. A `SegmentTimeline` beside a `duration` is the
//!   one that counts.
//!
//! The parser never panics, whatever the text, and does not call itself, so
//! no nesting overflows the stack. It never sizes an allocation from a
//! number in the text, and [`Limits`] bounds how much it keeps.
//!
//! # Protection
//!
//! [`Representation::protection`] and [`Manifest::protection`] say whether a
//! stream is clear or under DRM, and name the system. Any
//! `ContentProtection` counts, the generic `mp4protection` one alone too.
//! This crate decrypts nothing and does not hand out what a DRM client would
//! need: key ids, `pssh` data and licence links are not in the result.
//! [`protection`] answers the question alone, also for a manifest [`parse`]
//! refuses, and [`parse_or_refusal`] along with the refusal.

mod addressing;
mod duration;
mod error;
mod index;
mod manifest;
mod parser;
mod protection;
mod room;
mod template;
mod xml;

/// The URL type of this crate's API, from the `url` crate.
pub use url::Url;

pub use addressing::{
    Addressing, ByteRange, Resource, Segment, SegmentBase, SegmentList, SegmentTemplate, Segments,
    SingleFile,
};
pub use error::{DashError, IndexError, Refusal};
pub use index::{IndexReference, SegmentIndex, read_sidx};
pub use manifest::{AdaptationSet, ContentType, FrameRate, Manifest, Period, Representation};
pub use protection::{DrmSystem, Protection};

/// How much of a manifest the parser takes before it gives up.
///
/// A manifest is small for what it describes: one attribute can ask for a
/// million million segments. The limits keep a hostile or broken one from
/// turning into a very large amount of work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The most segments one representation may have. The default is
    /// 100 000: more than two days of two-second segments.
    pub max_segments: usize,
    /// The most periods, adaptation sets and representations, counted
    /// together. The default is 10 000.
    pub max_entries: usize,
    /// The most XML elements. The default is 500 000: a `SegmentTimeline`
    /// may have one for each segment, in every adaptation set.
    pub max_elements: usize,
    /// The most attributes of all elements together, namespaces not
    /// counted. The default is 1 000 000.
    ///
    /// Elements and attributes are kept until the manifest is made from
    /// them. An element takes 32 bytes and an attribute 16, so both limits
    /// together come to 32 MB beside the text.
    ///
    /// A day in two-second segments is 43 200 `S` elements. With `t`, `d` and
    /// `r` on each, that is 129 600 attributes, and seven such timelines fit
    /// in one manifest. With `t` and `d` eleven fit, as many as
    /// [`max_elements`](Self::max_elements) allows.
    pub max_attributes: usize,
    /// How deep elements may be nested. The default is 64. A manifest goes
    /// about 7 deep.
    pub max_depth: usize,
    /// The longest an attribute's value may be, in bytes as written. The
    /// default is 65 536.
    pub max_attribute_bytes: usize,
    /// The most memory a manifest may take beside its elements and
    /// attributes, in bytes. The default is 64 MiB.
    ///
    /// The text itself counts, what is copied out of it (values with an `&`
    /// in them, text in several parts), where the text inside elements is,
    /// and all that the parsed manifest is made of: links written out in full,
    /// lists and timelines, descriptions.
    /// One long address or pattern above ten thousand representations is a
    /// short text and is kept once for each of them. The count errs upwards,
    /// mostly to twice what is kept: a text or a list that grows gets up to
    /// twice the room it needs, and the shortest text 16 bytes.
    pub max_resolved_bytes: u64,
}

impl Limits {
    /// The most attributes one element may have.
    pub const MAX_ATTRIBUTES: usize = 128;

    /// The longest the name of an attribute may be, its namespace prefix
    /// included, and the longest the space around its `=`: 255 bytes. The
    /// names that DASH defines have far fewer than a hundred letters.
    pub const MAX_NAME_BYTES: usize = u8::MAX as usize;

    /// The longest a link may be as the manifest writes it, with all
    /// placeholders filled in, and after it is resolved against the address
    /// above it: 8192 bytes. Common servers refuse longer ones.
    pub const MAX_LINK_BYTES: usize = 8 * 1024;
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_segments: 100_000,
            max_entries: 10_000,
            max_elements: 500_000,
            max_attributes: 1_000_000,
            max_depth: 64,
            max_attribute_bytes: 64 * 1024,
            max_resolved_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Parses the text of a manifest that was fetched from `address`.
///
/// Links are resolved against `address` and the `BaseURL`s on the way to
/// them. Uses the default [`Limits`].
///
/// # Errors
///
/// See [`DashError`] and the crate documentation for what is refused.
pub fn parse(text: &str, address: &Url) -> Result<Manifest, DashError> {
    parse_with(text, address, &Limits::default())
}

/// [`parse`] with limits of the caller's choosing.
///
/// # Errors
///
/// See [`DashError`] and the crate documentation for what is refused.
pub fn parse_with(text: &str, address: &Url, limits: &Limits) -> Result<Manifest, DashError> {
    parse_or_refusal(text, address, limits).map_err(|refusal| refusal.error)
}

/// [`parse_with`], and what the manifest says about protection when it is
/// refused.
///
/// For a caller who names a protected stream as such, also when its segments
/// are described in a way that is refused. The answer comes from what was read
/// already. To ask [`protection`] afterwards would read the text again, beside
/// the memory the first reading left behind.
///
/// # Errors
///
/// Those of [`parse_with`], in a [`Refusal`].
pub fn parse_or_refusal(text: &str, address: &Url, limits: &Limits) -> Result<Manifest, Refusal> {
    parser::parse(text, address, limits)
}

/// What the `ContentProtection` elements of a manifest say, wherever they
/// stand, and nothing else.
///
/// [`Manifest::protection`] gives the same answer for a manifest that
/// [`parse`] reads. This one needs only the XML to be in order, so a
/// protected stream can be named as such even when its segments are
/// described in a way that is refused.
///
/// # Errors
///
/// When the text is not a manifest, not well-formed XML, or larger than the
/// default [`Limits`] allow.
pub fn protection(text: &str) -> Result<Protection, DashError> {
    parser::protection(text, &Limits::default())
}

/// The examples in the README are compiled and run with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
