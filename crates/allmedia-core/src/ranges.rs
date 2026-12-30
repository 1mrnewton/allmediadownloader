//! Which bytes of a download are on disk, in a form a window can draw.

use std::sync::Arc;

use allmedia_engine::RangeProgress;

/// The most ranges a job tells of. More could not be told apart on a bar,
/// and are only there when a download with many connections has been stopped
/// and gone on with again and again.
pub(crate) const MAX_RANGES: usize = 64;

/// Bytes of a download that are on disk, without a gap.
///
/// Of a video whose sound is a file of its own, the two are one row of
/// bytes: first all of the video, then all of the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobRange {
    /// The first byte.
    pub start: u64,
    /// The first byte after it that is not there. The same as `start` where
    /// a connection has only begun.
    pub end: u64,
    /// A connection is adding to it at `end`. One that has lost its server
    /// and waits to try again is not.
    pub is_writing: bool,
}

impl JobRange {
    fn len(&self) -> u64 {
        self.end - self.start
    }
}

/// How many bytes `ranges` hold.
pub(crate) fn held(ranges: &[JobRange]) -> u64 {
    let held = ranges.iter().map(JobRange::len);
    held.fold(0, u64::saturating_add)
}

/// What `ranges` have on disk, in the order of the file: neighbours that
/// touch as one, nothing for a range that is empty and has no connection,
/// and no more than [`MAX_RANGES`].
///
/// To get below that some gaps are closed: what is before such a gap moves up
/// to what is after it. So the ranges never overlap and always hold as many
/// bytes as there are; only some of their edges are off. The gaps are the
/// ones that move an edge the least, which is never by more than a 63rd part
/// of the bytes between the first range and the last that are missing (see
/// [`close_gaps`]).
pub(crate) fn job_ranges(ranges: impl IntoIterator<Item = RangeProgress>) -> Vec<JobRange> {
    let there = |range: RangeProgress| {
        let start = range.segment.start;
        JobRange {
            start,
            // Nobody has checked what a database holds.
            end: start.saturating_add(range.segment.downloaded),
            is_writing: range.is_receiving,
        }
    };
    let mut ranges: Vec<_> = (ranges.into_iter().map(there))
        .filter(|range| range.len() > 0 || range.is_writing)
        .collect();
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    ranges.dedup_by(|next, before| {
        let touch = before.end == next.start;
        if touch {
            before.end = next.end;
            // Nothing is added where something is already.
            before.is_writing = next.is_writing;
        }
        touch
    });
    close_gaps(&mut ranges);
    ranges
}

/// Leaves [`MAX_RANGES`] of `ranges`. Neighbours that become one are a run,
/// and the closed gaps of a run add up to how far its first range moves. So
/// what counts is the run with the most of them, and not the size of a gap:
/// many small ones in a row would add up.
///
/// With a limit for that sum, a run ends only where the gap after it would go
/// beyond the limit. So `n` runs miss more than `n - 1` times the limit, and
/// with a 63rd part of all that is missing there can be no 65th run.
pub(crate) fn close_gaps(ranges: &mut Vec<JobRange>) {
    let too_many = ranges.len().saturating_sub(MAX_RANGES);
    if too_many == 0 {
        return;
    }
    // Every gap belongs to the range after it.
    let gaps: Vec<_> = ranges
        .windows(2)
        .map(|pair| pair[1].start.saturating_sub(pair[0].end))
        .collect();
    let closed = |limit: u64| {
        let mut run = 0_u64;
        gaps.iter().map(move |gap| {
            let sum = run.saturating_add(*gap);
            let close = sum <= limit;
            run = if close { sum } else { 0 };
            close
        })
    };
    // The least limit that is enough.
    let missing = gaps.iter().copied().fold(0, u64::saturating_add);
    let (mut least, mut enough) = (0, missing.div_ceil(MAX_RANGES as u64 - 1));
    while least < enough {
        let limit = least + (enough - least) / 2;
        if closed(limit).filter(|close| *close).count() >= too_many {
            enough = limit;
        } else {
            least = limit + 1;
        }
    }
    let mut left = too_many;
    let closed: Vec<_> = closed(enough)
        .map(|close| {
            let close = close && left > 0;
            left -= usize::from(close);
            close
        })
        .collect();
    let mut closed = closed.into_iter();
    ranges.dedup_by(|next, before| {
        let close = closed.next().unwrap_or_default();
        if close {
            *before = JobRange {
                start: next.start.saturating_sub(before.len()),
                ..*next
            };
        }
        close
    });
}

/// Puts `ranges` where `shared` is, unless they are the same: then those who
/// have it go on sharing it.
pub(crate) fn share(shared: &mut Option<Arc<[JobRange]>>, ranges: Option<Vec<JobRange>>) {
    if shared.as_deref() != ranges.as_deref() {
        *shared = ranges.map(Arc::from);
    }
}

#[cfg(test)]
mod tests {
    use allmedia_engine::Segment;

    use super::*;

    fn range(start: u64, end: u64, downloaded: u64, is_receiving: bool) -> RangeProgress {
        RangeProgress {
            segment: Segment {
                start,
                end,
                downloaded,
            },
            is_receiving,
        }
    }

    fn on_disk(start: u64, end: u64, is_writing: bool) -> JobRange {
        JobRange {
            start,
            end,
            is_writing,
        }
    }

    #[test]
    fn ranges_are_in_the_order_of_the_file_and_as_few_as_can_be() {
        let ranges = job_ranges([
            range(0, 99, 100, false),
            range(300, 399, 0, true),
            range(200, 299, 20, false),
            // Taken from the first one, which has come up to it.
            range(100, 199, 30, true),
            range(400, 499, 0, false),
        ]);
        assert_eq!(
            ranges,
            [
                on_disk(0, 130, true),
                on_disk(200, 220, false),
                on_disk(300, 300, true),
            ]
        );
        assert_eq!(held(&ranges), 150);
        assert_eq!(job_ranges([]), []);
    }

    #[test]
    fn a_head_that_has_come_up_to_the_next_range_is_gone() {
        let ranges = job_ranges([range(0, 99, 100, true), range(100, 199, 50, false)]);
        assert_eq!(ranges, [on_disk(0, 150, false)]);
        // Nothing is there yet but the connection.
        let ranges = job_ranges([range(0, 99, 100, false), range(100, 199, 0, true)]);
        assert_eq!(ranges, [on_disk(0, 100, true)]);
    }

    #[test]
    fn many_ranges_are_told_as_some_that_hold_as_much() {
        const N: u64 = 1000;
        // Each 100 bytes long, with a gap that is never the same as the
        // next one.
        let many = |i: u64| {
            let gap = 1 + (i * 7919) % 899;
            range(i * 1000, i * 1000 + 999, 1000 - gap, i % 50 == 7)
        };
        for n in [MAX_RANGES as u64, MAX_RANGES as u64 + 1, 200, N] {
            let ranges = job_ranges((0..n).map(many));
            assert_eq!(ranges.len(), MAX_RANGES, "{n}");
            let there = (0..n).map(|i| many(i).segment.downloaded).sum::<u64>();
            assert_eq!(held(&ranges), there, "{n}");
            for pair in ranges.windows(2) {
                assert!(pair[0].end < pair[1].start, "{n}: {pair:?}");
            }
            assert!(ranges.last().is_some_and(|last| last.end <= n * 1000));
        }
    }

    /// How far the byte that is off the most is from its place.
    fn furthest_off(before: &[RangeProgress], told: &[JobRange]) -> u64 {
        // The n-th byte that is there, in both.
        let place = |n: u64| {
            let mut first = 0;
            for range in told {
                if n < first + range.len() {
                    return range.start + (n - first);
                }
                first += range.len();
            }
            panic!("byte {n} is not there");
        };
        let mut n = 0;
        let off = before.iter().map(|range| {
            let off = place(n).abs_diff(range.segment.start);
            n += range.segment.downloaded;
            off
        });
        off.max().unwrap()
    }

    #[test]
    fn no_edge_moves_by_more_than_a_63rd_part_of_what_is_missing() {
        // A file of 100,000 bytes per range: evenly half full, with gaps of
        // all sizes, and with one large gap among small ones.
        type Gap = fn(u64) -> u64;
        let gaps: [Gap; 4] = [
            |_| 50_000,
            |i| 1 + (i * 7919) % 99_999,
            |i| if i == 70 { 99_999 } else { 10 },
            |i| if i % 2 == 0 { 1 } else { 90_000 },
        ];
        for (kind, gap) in gaps.into_iter().enumerate() {
            for n in [65, 80, 128, 1000] {
                let before: Vec<_> = (0..n)
                    .map(|i| range(i * 100_000, i * 100_000 + 99_999, 100_000 - gap(i), false))
                    .collect();
                let told = job_ranges(before.clone());
                assert_eq!(told.len(), MAX_RANGES);
                let missing: u64 = (0..n - 1).map(gap).sum();
                let off = furthest_off(&before, &told);
                assert!(
                    off <= missing.div_ceil(63),
                    "{kind}, {n}: {off} of {missing}"
                );
            }
        }
        // The large gap stays, and what is around it moves by next to nothing.
        let before: Vec<_> = (0..100)
            .map(|i| {
                range(
                    i * 1000,
                    i * 1000 + 999,
                    if i == 70 { 1 } else { 999 },
                    false,
                )
            })
            .collect();
        assert_eq!(furthest_off(&before, &job_ranges(before.clone())), 1);
    }

    #[test]
    fn what_a_database_holds_is_no_reason_to_crash() {
        let odd = [
            range(u64::MAX, 0, u64::MAX, false),
            range(5, 9, u64::MAX, false),
            range(7, 9, 3, false),
        ];
        let _ = held(&job_ranges(odd));
        let end = u64::MAX - 1000;
        let many = (0..500).map(|i| range(if i < 250 { i * 2 } else { end + i }, 0, end, true));
        let _ = held(&job_ranges(many));
    }

    #[test]
    fn what_has_not_changed_is_shared() {
        let mut shared = None;
        let ranges = |end| Some(vec![on_disk(0, end, true)]);
        share(&mut shared, ranges(5));
        let before = shared.clone();
        share(&mut shared, ranges(5));
        let same = before.as_ref().zip(shared.as_ref());
        assert!(same.is_some_and(|(before, now)| Arc::ptr_eq(before, now)));
        share(&mut shared, ranges(6));
        assert_eq!(shared.as_deref(), ranges(6).as_deref());
        share(&mut shared, None);
        assert_eq!(shared, None);
    }
}
