//! Files that several periods share. No I/O.
//!
//! A file can be cut into periods without being cut itself: each period names
//! the whole of it, and says at which time of the media it begins
//! (`presentationTimeOffset`). Its list then holds segments the period does
//! not play, and one after the other the lists hold everything twice. Here
//! each period keeps what it plays.
//!
//! Sound is often cut at other times than pictures. Then the segment at the
//! edge of a period is in the next one as well. When the media goes straight
//! on from one to the other, the first of them has it.

use super::layout::{Section, Segment};
use crate::StreamError;

/// How far apart two times may be that are meant to be the same, in seconds.
/// Manifests round the lengths of periods, and those of segments apart from
/// them.
const LEEWAY: f64 = 0.1;

/// Told where a part of a file would be fetched twice.
const TWICE: StreamError =
    StreamError::Unsupported("a stream with two periods that use the same part of a file");

impl Segment {
    /// When it begins and ends to play in a period of this length, in seconds
    /// from the start of the period. `None` when the manifest does not say.
    fn span(&self, period: Option<f64>) -> Option<(f64, f64)> {
        let (start, length) = self.start.zip(self.duration)?;
        let end = (start + length).min(period.unwrap_or(f64::INFINITY));
        Some((start.max(0.0), end))
    }

    /// How many seconds it lasts, and how many of them play in a period of
    /// this length. `None` when the manifest does not say when it plays.
    fn times(&self, period: Option<f64>) -> Option<(f64, f64)> {
        let (from, to) = self.span(period)?;
        Some((self.duration?, to - from))
    }

    /// Whether it plays in a period of this length for longer than an edge
    /// that was rounded would let it.
    pub(super) fn plays_in(&self, period: Option<f64>) -> bool {
        self.times(period)
            .is_none_or(|(length, played)| played >= leeway(length))
    }

    /// The seconds of it that play there, if it does.
    pub(super) fn played_in(&self, period: Option<f64>) -> Option<f64> {
        let (_, played) = self.times(period)?;
        Some(if self.plays_in(period) { played } else { 0.0 })
    }

    /// Whether it plays there from start to end.
    fn is_whole_in(&self, period: Option<f64>) -> bool {
        self.times(period)
            .is_none_or(|(length, played)| played > length - leeway(length))
    }
}

/// Of a short segment never more than half: one of two periods has it.
fn leeway(length: f64) -> f64 {
    LEEWAY.min(length / 2.0)
}

/// A segment in the list of its period.
struct Listing<'a> {
    /// The number of the period, and the segment's place in it.
    at: (usize, usize),
    section: &'a Section,
    segment: &'a Segment,
}

impl Listing<'_> {
    fn url(&self) -> &str {
        self.segment.url.as_str()
    }

    /// Its bytes, the end not included.
    fn bytes(&self) -> (u64, u64) {
        let range = self.segment.range;
        range.map_or((0, u64::MAX), |range| (range.offset, range.end()))
    }

    /// When it starts on the media's own clock.
    fn media_time(&self) -> f64 {
        self.section.offset + self.segment.start.unwrap_or_default()
    }

    /// Which part of the media its period plays of it, on the same clock.
    fn played(&self) -> Option<(f64, f64)> {
        let (from, to) = self.segment.span(self.section.seconds())?;
        Some((self.section.offset + from, self.section.offset + to))
    }
}

/// Takes out of each period what it does not play of a file that another one
/// uses as well.
///
/// A segment of which two periods play the same stays in both: an advert may
/// be shown twice.
///
/// # Errors
///
/// [`StreamError::Unsupported`] when two periods play different parts of a
/// segment and do not go on from one to the other, when two periods cut a file up in
/// different ways, and when nothing is left of a period.
pub(super) fn keep_what_plays(sections: &mut [Section]) -> Result<(), StreamError> {
    let dropped = not_played(sections)?;
    for (section, places) in sections.iter_mut().zip(dropped) {
        if places.is_empty() {
            continue;
        }
        if places.len() == section.segments.len() {
            return Err(TWICE);
        }
        // Before, as a segment that goes to the period before plays in both.
        section.time_what_plays();
        section.remove(&places);
    }
    Ok(())
}

/// For each section the places of the segments to take out, in order.
fn not_played(sections: &[Section]) -> Result<Vec<Vec<usize>>, StreamError> {
    let mut listings: Vec<Listing<'_>> = Vec::new();
    for (number, section) in sections.iter().enumerate() {
        let segments = section.segments.iter().enumerate();
        listings.extend(segments.map(|(place, segment)| Listing {
            at: (number, place),
            section,
            segment,
        }));
    }
    listings.sort_unstable_by(|a, b| (a.url(), a.bytes(), a.at).cmp(&(b.url(), b.bytes(), b.at)));

    let mut dropped = vec![Vec::new(); sections.len()];
    for file in listings.chunk_by(|a, b| a.url() == b.url()) {
        if file.iter().all(|listing| listing.at.0 == file[0].at.0) {
            continue;
        }
        let mut before: Option<&Listing<'_>> = None;
        for listing in file {
            let (section, place) = listing.at;
            let has_it = before.is_some_and(|before| goes_on(before, listing));
            if has_it || !listing.segment.plays_in(listing.section.seconds()) {
                dropped[section].push(place);
                continue;
            }
            // `before` is the one that reaches the furthest into the file.
            if let Some(before) = before
                && before.at.0 != section
                && before.bytes().1 > listing.bytes().0
                && !is_repeat(before, listing)
            {
                return Err(TWICE);
            }
            if before.is_none_or(|before| before.bytes().1 <= listing.bytes().1) {
                before = Some(listing);
            }
        }
    }
    for places in &mut dropped {
        places.sort_unstable();
    }
    Ok(dropped)
}

/// Whether two periods play the same of the same segment: all of it, or as
/// far as both of them go. The last segment of a period often lasts longer
/// than the period, by its index or because all have one duration.
fn is_repeat(one: &Listing<'_>, other: &Listing<'_>) -> bool {
    let is_whole = |it: &Listing<'_>| it.segment.is_whole_in(it.section.seconds());
    let play_the_same = || {
        let spans = one.played().zip(other.played());
        spans.is_some_and(|(one, other)| are_close(one.0, other.0) && are_close(one.1, other.1))
    };
    one.bytes() == other.bytes()
        && are_close(one.media_time(), other.media_time())
        && (is_whole(one) && is_whole(other) || play_the_same())
}

/// Whether this is one segment in two periods that follow each other, in the
/// stream and in the media: it begins in `one` and ends in `next`.
fn goes_on(one: &Listing<'_>, next: &Listing<'_>) -> bool {
    let period = one.section.seconds();
    let end = period.map(|period| one.section.offset + period);
    one.bytes() == next.bytes()
        && one.at.0 + 1 == next.at.0
        && are_close(one.media_time(), next.media_time())
        && end.is_some_and(|end| are_close(end, next.section.offset))
}

/// Of the same media at two times of its own clock one is not true, and then
/// there is no telling what a period plays.
fn are_close(one: f64, other: f64) -> bool {
    (one - other).abs() <= LEEWAY
}
