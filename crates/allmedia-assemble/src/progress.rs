//! Several parts' progress as one.

use allmedia_engine::Segment;

use crate::record::StreamProgress;

/// What an assembly is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// The parts are on their way.
    Downloading,
    /// The parts are complete and are being put together.
    Finishing,
}

/// A snapshot of one assembly.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Progress {
    /// Bytes on disk, all parts together. It can step down a little: a piece
    /// of a stream that fails gives its bytes back.
    pub downloaded: u64,
    /// The size of all parts together, once every part's is known or
    /// estimated.
    pub total: Option<u64>,
    /// Whether `total` is an estimate: the size of a stream is known only
    /// when its last piece is there.
    pub estimated: bool,
    /// Connections in use, all parts together. For a stream, the number of
    /// pieces that are being fetched.
    pub connections: u16,
    /// What is going on.
    pub phase: Phase,
    /// The share of the finish that is done, from 0.0 to 1.0. `None` while
    /// downloading, and when the media backend can't tell.
    pub finished: Option<f32>,
    /// What is there of each range, for a segment bar: the ranges of all
    /// parts, laid end to end in the order of the parts. As in the engine, a
    /// range holds its `end`. `None` when a part
    /// is a stream, or while a part's size is not known.
    pub ranges: Option<Vec<Segment>>,
}

impl Progress {
    /// The share of the bytes that is there, from 0.0 to 1.0, if the total
    /// is known or estimated.
    pub fn fraction(&self) -> Option<f64> {
        match self.total? {
            0 => Some(1.0),
            total => Some((self.downloaded as f64 / total as f64).min(1.0)),
        }
    }
}

/// One part's share of a [`Progress`].
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PartProgress {
    pub(crate) downloaded: u64,
    pub(crate) total: Option<u64>,
    pub(crate) estimated: bool,
    pub(crate) connections: u16,
    pub(crate) ranges: Option<Vec<Segment>>,
}

impl PartProgress {
    /// A part of which everything is there.
    pub(crate) fn complete(bytes: u64, is_stream: bool) -> Self {
        Self::file(bytes, Some(bytes), None, 0).without_ranges(is_stream)
    }

    /// A file. Without `ranges` of its own it counts as one, filled from the
    /// start.
    pub(crate) fn file(
        downloaded: u64,
        total: Option<u64>,
        ranges: Option<Vec<Segment>>,
        connections: u16,
    ) -> Self {
        // The last byte is a part of a range, so nothing has no range.
        let whole = |total: u64| {
            let end = total.checked_sub(1);
            end.map(|end| Segment {
                start: 0,
                end,
                downloaded: downloaded.min(total),
            })
            .into_iter()
            .collect()
        };
        Self {
            downloaded,
            total,
            estimated: false,
            connections,
            ranges: ranges.or_else(|| total.map(whole)),
        }
    }

    /// A stream that has `parallel` pieces on their way at the most.
    pub(crate) fn stream(now: StreamProgress, parallel: usize) -> Self {
        let left = now.pieces_total.saturating_sub(now.pieces);
        Self {
            downloaded: now.bytes,
            total: estimate(now, parallel),
            estimated: left > 0,
            connections: parallel.min(left).try_into().unwrap_or(u16::MAX),
            ranges: None,
        }
    }

    fn without_ranges(mut self, yes: bool) -> Self {
        if yes {
            self.ranges = None;
        }
        self
    }
}

/// The size of a stream from what has arrived of it. `bytes` counts pieces
/// that are on their way too: each is taken for half there.
fn estimate(now: StreamProgress, parallel: usize) -> Option<u64> {
    let left = now.pieces_total.saturating_sub(now.pieces);
    if left == 0 {
        return (now.pieces_total > 0).then_some(now.bytes);
    }
    if now.pieces == 0 {
        return None;
    }
    let arrived = now.pieces as f64 + parallel.min(left) as f64 / 2.0;
    let total = now.bytes as f64 * now.pieces_total as f64 / arrived;
    Some((total as u64).max(now.bytes))
}

/// All parts as one download.
pub(crate) fn sum(parts: &[PartProgress], phase: Phase, finished: Option<f32>) -> Progress {
    Progress {
        downloaded: parts.iter().map(|part| part.downloaded).sum(),
        total: parts.iter().map(|part| part.total).sum(),
        estimated: parts.iter().any(|part| part.estimated),
        connections: parts
            .iter()
            .fold(0, |all, part| part.connections.saturating_add(all)),
        phase,
        finished,
        ranges: end_to_end(parts),
    }
}

fn end_to_end(parts: &[PartProgress]) -> Option<Vec<Segment>> {
    let mut all = Vec::new();
    let mut offset = 0;
    for part in parts {
        let ranges = part.ranges.as_ref()?;
        all.extend(ranges.iter().map(|range| Segment {
            start: range.start + offset,
            end: range.end + offset,
            downloaded: range.downloaded,
        }));
        offset += part.total?;
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: u64, end: u64, downloaded: u64) -> Segment {
        Segment {
            start,
            end,
            downloaded,
        }
    }

    fn at(bytes: u64, pieces: usize, pieces_total: usize) -> StreamProgress {
        StreamProgress {
            bytes,
            pieces,
            pieces_total,
        }
    }

    #[test]
    fn files_add_up_and_their_ranges_follow_each_other() {
        let ranges = vec![range(0, 59, 20), range(60, 99, 5)];
        let parts = [
            PartProgress::file(25, Some(100), Some(ranges), 2),
            PartProgress::complete(40, false),
        ];
        let all = sum(&parts, Phase::Downloading, None);
        assert_eq!((all.downloaded, all.total), (65, Some(140)));
        assert_eq!((all.connections, all.estimated), (2, false));
        assert_eq!(
            all.ranges,
            Some(vec![
                range(0, 59, 20),
                range(60, 99, 5),
                range(100, 139, 40)
            ])
        );
        assert!((all.fraction().expect("a total") - 65.0 / 140.0).abs() < 1e-9);
    }

    #[test]
    fn an_empty_file_has_no_range() {
        let parts = [
            PartProgress::complete(0, false),
            PartProgress::complete(5, false),
        ];
        let all = sum(&parts, Phase::Downloading, None);
        assert_eq!(
            (all.total, all.ranges),
            (Some(5), Some(vec![range(0, 4, 5)]))
        );
    }

    #[test]
    fn an_unknown_part_makes_the_total_unknown() {
        let parts = [
            PartProgress::complete(40, false),
            PartProgress::file(10, None, None, 1),
        ];
        let all = sum(&parts, Phase::Downloading, None);
        assert_eq!((all.downloaded, all.total, all.ranges), (50, None, None));
    }

    #[test]
    fn a_streams_total_is_an_estimate_until_its_last_piece() {
        // Ten pieces of 100 bytes, four at a time, each half there.
        let part = PartProgress::stream(at(400, 2, 10), 4);
        assert_eq!((part.total, part.estimated), (Some(1000), true));
        assert_eq!(part.connections, 4);
        // Nothing to go by yet.
        assert_eq!(PartProgress::stream(at(50, 0, 10), 4).total, None);
        // The last piece is on its way.
        assert_eq!(PartProgress::stream(at(900, 9, 10), 4).connections, 1);
        let done = PartProgress::stream(at(1000, 10, 10), 4);
        assert_eq!((done.total, done.estimated), (Some(1000), false));
        // Before the playlist is read there is no stream at all.
        assert_eq!(PartProgress::stream(at(0, 0, 0), 4).total, None);
        // A stream has no ranges to show, also when it is complete.
        assert_eq!(PartProgress::complete(9, true).ranges, None);
    }
}
