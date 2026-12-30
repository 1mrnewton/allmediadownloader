//! Several parts' progress as one.

use allmedia_engine::{RangeProgress, Segment};

use crate::record::{Saved, StreamProgress};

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
    /// Whether `total` is an estimate. That of a stream is, until the size of
    /// its last piece is known: say "about". It is never below `downloaded`,
    /// and moves so little that [`fraction`](Self::fraction) does not fall
    /// noticeably, unless bytes are lost.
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
    /// range holds its `end`. What they hold adds up to `downloaded`. `None`
    /// when a part is a stream, or while a part's size is not known.
    pub ranges: Option<Vec<RangeProgress>>,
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
    pub(crate) ranges: Option<Vec<RangeProgress>>,
}

impl PartProgress {
    /// A part that stands still.
    pub(crate) fn resting(saved: &Saved, is_stream: bool) -> Self {
        match saved {
            Saved::Nothing => Self::default(),
            Saved::File(state) => {
                let at_rest = |segment: &Segment| RangeProgress {
                    segment: *segment,
                    is_receiving: false,
                };
                let ranges = state.segments.iter().map(at_rest).collect();
                Self::file(0, Some(state.total), Some(ranges), 0)
            }
            Saved::Stream(now) => {
                let is_all = now.pieces_total > 0 && now.pieces == now.pieces_total;
                Self::stream(*now, 0, !is_all)
            }
            Saved::Complete { bytes } => Self::complete(*bytes, is_stream),
        }
    }

    /// A part of which everything is there.
    pub(crate) fn complete(bytes: u64, is_stream: bool) -> Self {
        Self::file(bytes, Some(bytes), None, 0).without_ranges(is_stream)
    }

    /// A file. Its `ranges` say how many bytes there are, and without any it
    /// counts as one that is filled from the start with `downloaded`.
    pub(crate) fn file(
        downloaded: u64,
        total: Option<u64>,
        ranges: Option<Vec<RangeProgress>>,
        connections: u16,
    ) -> Self {
        // The last byte is a part of a range, so nothing has no range.
        let whole = |total: u64| {
            let end = total.checked_sub(1);
            end.map(|end| RangeProgress {
                segment: Segment {
                    start: 0,
                    end,
                    downloaded: downloaded.min(total),
                },
                is_receiving: connections > 0,
            })
            .into_iter()
            .collect()
        };
        let held = |ranges: &Vec<RangeProgress>| {
            let held = ranges.iter().map(|range| range.segment.downloaded);
            held.fold(0, u64::saturating_add)
        };
        let downloaded = ranges.as_ref().map_or(downloaded, held);
        Self {
            downloaded,
            total,
            estimated: false,
            connections,
            ranges: ranges.or_else(|| total.map(whole)),
        }
    }

    /// A stream that has `active` pieces on their way.
    pub(crate) fn stream(now: StreamProgress, active: usize, estimated: bool) -> Self {
        // The records of older versions do not say how large it is.
        // Nor does a folder say how many pieces there will be.
        let by_piece = || {
            if now.pieces == 0 || now.pieces > now.pieces_total {
                return None;
            }
            let all = u128::from(now.bytes) * now.pieces_total as u128 / now.pieces as u128;
            u64::try_from(all).ok()
        };
        let total = now.total.or_else(by_piece);
        Self {
            downloaded: now.bytes,
            total: total.map(|total| total.max(now.bytes)),
            estimated,
            connections: active.try_into().unwrap_or(u16::MAX),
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

/// Keeps the percentage from falling because an estimate grew.
///
/// The total of a stream is corrected all the time, a little in both
/// directions. A download that says 41 % and then 37 % looks broken, though
/// nothing is lost. So once a twentieth is there, the total is held where the
/// percentage stays within half a point of the highest one that was shown, and
/// lets go as bytes arrive. It is the sum of all parts that is held, since
/// that is what is shown.
#[derive(Debug, Default)]
pub(crate) struct Steady {
    downloaded: u64,
    /// The highest share so far, from 0.0 to 1.0.
    highest: f64,
}

/// How far the share may fall below the highest one.
const SLACK: f64 = 0.005;
/// Below this share the estimate is young and may move.
const SETTLED: f64 = 0.05;

impl Steady {
    pub(crate) fn hold(&mut self, now: &mut Progress) {
        let Some(total) = now.total.filter(|total| *total > 0) else {
            return;
        };
        let downloaded = now.downloaded as f64;
        if now.downloaded < self.downloaded {
            // Bytes are lost, and the share falls with them.
            self.highest *= downloaded / self.downloaded as f64;
        }
        self.downloaded = now.downloaded;
        let lowest = self.highest - SLACK;
        if self.highest >= SETTLED && downloaded / (total as f64) < lowest {
            let held = (downloaded / lowest) as u64;
            now.total = Some(held.clamp(now.downloaded, total));
            // Also when the parts know better by now.
            now.estimated = true;
        }
        self.highest = self.highest.max(now.fraction().unwrap_or_default());
    }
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

pub(crate) fn end_to_end(parts: &[PartProgress]) -> Option<Vec<RangeProgress>> {
    let mut all = Vec::new();
    let mut offset = 0;
    for part in parts {
        let ranges = part.ranges.as_ref()?;
        all.extend(ranges.iter().map(|range| RangeProgress {
            // Nobody has checked what a database holds.
            segment: Segment {
                start: range.segment.start.saturating_add(offset),
                end: range.segment.end.saturating_add(offset),
                downloaded: range.segment.downloaded,
            },
            ..*range
        }));
        offset = part.total?.saturating_add(offset);
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: u64, end: u64, downloaded: u64) -> RangeProgress {
        RangeProgress {
            segment: Segment {
                start,
                end,
                downloaded,
            },
            is_receiving: false,
        }
    }

    fn at(bytes: u64, pieces: usize, pieces_total: usize) -> StreamProgress {
        StreamProgress {
            bytes,
            pieces,
            pieces_total,
            total: None,
        }
    }

    #[test]
    fn files_add_up_and_their_ranges_follow_each_other() {
        let receiving = RangeProgress {
            is_receiving: true,
            ..range(60, 99, 5)
        };
        let ranges = vec![range(0, 59, 20), receiving];
        let parts = [
            // The ranges were read a moment later than the number.
            PartProgress::file(24, Some(100), Some(ranges), 2),
            PartProgress::complete(40, false),
        ];
        let all = sum(&parts, Phase::Downloading, None);
        assert_eq!((all.downloaded, all.total), (65, Some(140)));
        assert_eq!((all.connections, all.estimated), (2, false));
        assert_eq!(
            all.ranges,
            Some(vec![range(0, 59, 20), receiving, range(100, 139, 40)])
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
    fn a_stream_has_the_total_it_is_told() {
        let told = StreamProgress {
            total: Some(1000),
            ..at(400, 2, 10)
        };
        let part = PartProgress::stream(told, 4, true);
        assert_eq!((part.total, part.estimated), (Some(1000), true));
        assert_eq!(part.connections, 4);
        // Never less than what is there.
        let more = StreamProgress {
            total: Some(300),
            ..told
        };
        assert_eq!(PartProgress::stream(more, 0, true).total, Some(400));
        // An old record says nothing.
        assert_eq!(
            PartProgress::stream(at(400, 2, 10), 0, true).total,
            Some(2000)
        );
        assert_eq!(PartProgress::stream(at(50, 0, 10), 0, true).total, None);
        assert_eq!(PartProgress::stream(at(50, 3, 0), 0, true).total, None);
        // A stream has no ranges to show, also when it is complete.
        assert_eq!(PartProgress::complete(9, true).ranges, None);
        let resting = |now| PartProgress::resting(&Saved::Stream(now), true);
        assert!(resting(told).estimated);
        assert!(!resting(at(1000, 10, 10)).estimated);
        assert!(resting(at(0, 0, 0)).estimated, "nothing is known yet");
    }

    /// The numbers a user sees, one after the other.
    fn shown(steady: &mut Steady, downloaded: u64, total: Option<u64>) -> (u64, u64, bool) {
        let part = PartProgress {
            downloaded,
            total,
            ..PartProgress::default()
        };
        let mut now = sum(&[part], Phase::Downloading, None);
        steady.hold(&mut now);
        (now.downloaded, now.total.unwrap_or_default(), now.estimated)
    }

    #[test]
    fn a_growing_estimate_does_not_take_the_percentage_down() {
        let mut steady = Steady::default();
        // At the very start it may.
        assert_eq!(shown(&mut steady, 10, Some(500)), (10, 500, false));
        assert_eq!(shown(&mut steady, 10, Some(1000)), (10, 1000, false));
        assert_eq!(shown(&mut steady, 0, None), (0, 0, false));
        assert_eq!(shown(&mut steady, 400, Some(1000)), (400, 1000, false));
        // 40 % stays 39.5 %, and comes true as bytes arrive.
        assert_eq!(shown(&mut steady, 400, Some(1600)), (400, 1012, true));
        assert_eq!(shown(&mut steady, 600, Some(1600)), (600, 1518, true));
        assert_eq!(shown(&mut steady, 640, Some(1600)), (640, 1600, false));
        // A smaller one counts at once.
        assert_eq!(shown(&mut steady, 640, Some(1280)), (640, 1280, false));
        // Bytes that are lost are lost.
        assert_eq!(shown(&mut steady, 320, Some(1280)), (320, 1280, false));
        assert_eq!(shown(&mut steady, 1280, Some(1280)), (1280, 1280, false));
    }

    /// One stream part of a made-up download: six connections that bring
    /// their pieces evenly, a slice at a time.
    struct Part {
        pieces: Vec<u64>,
        sizes: allmedia_stream::Sizes,
        got: Vec<u64>,
    }

    impl Part {
        /// `stated` is the bandwidth over the real average.
        fn new(pieces: Vec<u64>, stated: f64) -> Self {
            const SECONDS: f64 = 4.0;
            let bytes: u64 = pieces.iter().sum();
            let average = bytes as f64 * 8.0 / (SECONDS * pieces.len() as f64);
            let seconds = pieces.iter().map(|_| Some(SECONDS));
            Self {
                sizes: allmedia_stream::Sizes::new(seconds, Some((average * stated) as u64)),
                got: vec![0; pieces.len()],
                pieces,
            }
        }

        fn step(&mut self, slice: u64) {
            let open: Vec<usize> = (0..self.pieces.len())
                .filter(|index| self.got[*index] < self.pieces[*index])
                .take(6)
                .collect();
            for index in open {
                // Its size comes with its answer.
                self.sizes.settle(index, self.pieces[index]);
                self.got[index] = (self.got[index] + slice).min(self.pieces[index]);
            }
        }

        fn progress(&self) -> PartProgress {
            let estimate = self.sizes.estimate();
            let now = StreamProgress {
                bytes: self.got.iter().sum(),
                pieces: 0,
                pieces_total: self.pieces.len(),
                total: estimate.total,
            };
            PartProgress::stream(now, 6, estimate.estimated)
        }
    }

    #[test]
    fn from_a_tenth_on_the_total_is_right_and_the_percentage_goes_up() {
        let equal = |size: u64| vec![size; 60];
        // From half the average to half as much again, in no order.
        let unequal = |size: u64| -> Vec<u64> {
            let share = |index: u64| size / 2 + size * (index * 37 % 60) / 60;
            (0..60).map(share).collect()
        };
        let quiet_start = |size: u64| -> Vec<u64> {
            let share = |index: u64| if index < 4 { size * 3 / 4 } else { size };
            (0..60).map(share).collect()
        };
        let cases: [(&str, Vec<u64>, Vec<u64>); 3] = [
            ("equal", equal(500_000), equal(60_000)),
            ("unequal", unequal(500_000), unequal(60_000)),
            ("quiet start", quiet_start(500_000), equal(60_000)),
        ];
        for (name, picture, sound) in cases {
            for stated in [0.8, 1.0, 2.0] {
                let real: u64 = picture.iter().chain(&sound).sum();
                let mut parts = [
                    Part::new(picture.clone(), stated),
                    Part::new(sound.clone(), stated),
                ];
                let mut steady = Steady::default();
                let mut highest: f64 = 0.0;
                loop {
                    let both: Vec<PartProgress> = parts.iter().map(Part::progress).collect();
                    let mut now = sum(&both, Phase::Downloading, None);
                    steady.hold(&mut now);
                    let Some(total) = now.total else {
                        // What the playlist states is no size yet.
                        assert_eq!(now.downloaded, 0, "{name}, {stated}");
                        parts.iter_mut().for_each(|part| part.step(16 * 1024));
                        continue;
                    };
                    let what = format!("{name}, {stated}: {} of {total}", now.downloaded);
                    assert!(total >= now.downloaded, "{what}");
                    if now.downloaded * 10 >= real {
                        let off = total.abs_diff(real) as f64 / real as f64;
                        assert!(off <= 0.15, "{what}, really {real}");
                        let share = now.fraction().expect("a total");
                        assert!(share > highest - 0.01, "{what}, after {highest}");
                        highest = highest.max(share);
                    }
                    if now.downloaded == real {
                        assert!(!now.estimated && total == real, "{what}");
                        break;
                    }
                    parts.iter_mut().for_each(|part| part.step(16 * 1024));
                }
            }
        }
    }
}
