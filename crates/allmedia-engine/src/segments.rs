//! The segment table: which byte ranges exist, who is downloading each one,
//! and how far each has got. Pure logic, no I/O, so the splitting and stealing
//! rules can be tested on their own.
//!
//! ## Dynamic segmentation
//!
//! A download starts with up to `connections` equal ranges. When a worker
//! finishes its range it doesn't go idle: it takes the **second half of the
//! largest range still in progress** (as long as both halves stay at least
//! `min_split` bytes). The slow worker keeps the first half and stops when it
//! reaches its new, earlier end. This keeps every connection busy until the
//! very end, which is where most of IDM's speed comes from.
//!
//! ## Reservations
//!
//! A worker writes in two steps: `reserve` (claim the next bytes of its range
//! for a buffer it's about to write) and `commit` (the write finished). A
//! steal splits *after* the reserved bytes, so a thief can never be handed
//! bytes that are already being written.

use serde::{Deserialize, Serialize};

/// One byte range of a download. `end` is inclusive, matching HTTP
/// `Range: bytes=start-end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    /// Bytes written to disk so far, counted from `start`.
    pub downloaded: u64,
}

impl Segment {
    pub fn new(start: u64, end: u64) -> Self {
        debug_assert!(start <= end, "segment start {start} > end {end}");
        Self {
            start,
            end,
            downloaded: 0,
        }
    }

    #[allow(clippy::len_without_is_empty)] // a segment always holds at least one byte
    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    /// Offset of the next byte to fetch.
    pub fn cursor(&self) -> u64 {
        self.start + self.downloaded
    }

    pub fn remaining(&self) -> u64 {
        self.len().saturating_sub(self.downloaded)
    }

    pub fn is_done(&self) -> bool {
        self.remaining() == 0
    }

    /// Value for the HTTP `Range` header covering what is still missing.
    pub fn range_header(&self) -> String {
        format!("bytes={}-{}", self.cursor(), self.end)
    }
}

/// A range of a running download, and whether it is being filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeProgress {
    pub segment: Segment,
    /// A connection has the range and receives data for it. Not while it
    /// waits: for its turn, for the first byte, or to try again.
    pub is_receiving: bool,
}

/// Index of a segment inside a [`SegmentTable`]. Stable for the table's life:
/// segments are only ever appended, never removed.
pub type SegmentIdx = usize;

#[derive(Debug, Clone)]
struct Slot {
    seg: Segment,
    /// Bytes claimed by `reserve` but not yet committed.
    reserved: u64,
    /// Worker currently downloading this segment.
    owner: Option<usize>,
    /// Its connection has brought data and is still open.
    is_receiving: bool,
}

impl Slot {
    fn new(seg: Segment, owner: Option<usize>) -> Self {
        Self {
            seg,
            reserved: 0,
            owner,
            is_receiving: false,
        }
    }

    /// First byte nobody has claimed yet.
    fn free_cursor(&self) -> u64 {
        self.seg.cursor() + self.reserved
    }

    fn unclaimed(&self) -> u64 {
        self.seg.remaining().saturating_sub(self.reserved)
    }
}

/// All segments of one download.
#[derive(Debug, Clone)]
pub struct SegmentTable {
    slots: Vec<Slot>,
    min_split: u64,
}

impl SegmentTable {
    /// Splits `total` bytes into up to `connections` equal ranges, none smaller
    /// than `min_split` (except a file smaller than that, which gets one range).
    pub fn plan(total: u64, connections: usize, min_split: u64) -> Self {
        let min_split = min_split.max(1);
        if total == 0 {
            return Self {
                slots: Vec::new(),
                min_split,
            };
        }
        let by_size = (total / min_split).max(1);
        let count = (connections.max(1) as u64).min(by_size);
        let base = total / count;
        let extra = total % count;

        let mut slots = Vec::with_capacity(count as usize);
        let mut start = 0;
        for i in 0..count {
            // Spread the remainder over the first `extra` segments.
            let len = base + u64::from(i < extra);
            slots.push(Slot::new(Segment::new(start, start + len - 1), None));
            start += len;
        }
        Self { slots, min_split }
    }

    /// Rebuilds a table from saved segments (resume).
    pub fn from_segments(segments: &[Segment], min_split: u64) -> Self {
        Self {
            slots: segments.iter().map(|&seg| Slot::new(seg, None)).collect(),
            min_split: min_split.max(1),
        }
    }

    pub fn segments(&self) -> Vec<Segment> {
        self.slots.iter().map(|s| s.seg).collect()
    }

    /// The segments as [`SegmentTable::segments`] gives them, and which of
    /// them are being filled.
    pub fn ranges(&self) -> Vec<RangeProgress> {
        let range = |slot: &Slot| RangeProgress {
            segment: slot.seg,
            is_receiving: slot.is_receiving,
        };
        self.slots.iter().map(range).collect()
    }

    pub fn segment(&self, idx: SegmentIdx) -> Segment {
        self.slots[idx].seg
    }

    pub fn downloaded(&self) -> u64 {
        self.slots.iter().map(|s| s.seg.downloaded).sum()
    }

    pub fn is_complete(&self) -> bool {
        self.slots.iter().all(|s| s.seg.is_done())
    }

    /// Gives `worker` something to download: an unowned unfinished segment if
    /// there is one, otherwise the second half of the biggest segment in
    /// progress. `None` means there is nothing left worth taking.
    pub fn claim(&mut self, worker: usize) -> Option<SegmentIdx> {
        if let Some(idx) = self
            .slots
            .iter()
            .position(|s| s.owner.is_none() && !s.seg.is_done())
        {
            self.slots[idx].owner = Some(worker);
            return Some(idx);
        }
        self.steal(worker)
    }

    /// Whether [`SegmentTable::claim`] would hand something out right now.
    /// For a worker that has to wait for a connection first: no point in
    /// asking for one when there is no range to use it on.
    pub fn claimable(&self) -> bool {
        self.slots
            .iter()
            .any(|s| s.owner.is_none() && !s.seg.is_done())
            || self.victim().is_some()
    }

    /// The segment in progress with the most bytes nobody has claimed, if
    /// both of its halves would stay worth a connection of their own.
    fn victim(&self) -> Option<(SegmentIdx, u64)> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.owner.is_some())
            .map(|(i, s)| (i, s.unclaimed()))
            .max_by_key(|&(_, unclaimed)| unclaimed)
            .filter(|&(_, unclaimed)| unclaimed >= self.min_split * 2)
    }

    fn steal(&mut self, worker: usize) -> Option<SegmentIdx> {
        let (victim, unclaimed) = self.victim()?;
        let slot = &mut self.slots[victim];
        let mid = slot.free_cursor() + unclaimed / 2;
        let old_end = slot.seg.end;
        slot.seg.end = mid - 1;

        self.slots
            .push(Slot::new(Segment::new(mid, old_end), Some(worker)));
        Some(self.slots.len() - 1)
    }

    /// Lets go of a segment (worker stopped or failed). Its progress is kept;
    /// another worker can claim the rest.
    pub fn release(&mut self, idx: SegmentIdx) {
        let slot = &mut self.slots[idx];
        slot.owner = None;
        slot.reserved = 0;
        slot.is_receiving = false;
    }

    /// Notes whether a connection brings data for the segment.
    pub fn set_receiving(&mut self, idx: SegmentIdx, is_receiving: bool) {
        self.slots[idx].is_receiving = is_receiving;
    }

    /// Claims up to `want` bytes at the segment's cursor for a pending write.
    /// Returns `(offset, len)`; `len` is 0 once the segment is finished (or its
    /// end moved before the cursor because of a steal).
    pub fn reserve(&mut self, idx: SegmentIdx, want: u64) -> (u64, u64) {
        let slot = &mut self.slots[idx];
        let offset = slot.free_cursor();
        let len = want.min(slot.unclaimed());
        slot.reserved += len;
        (offset, len)
    }

    /// Marks `len` reserved bytes as written.
    pub fn commit(&mut self, idx: SegmentIdx, len: u64) {
        let slot = &mut self.slots[idx];
        debug_assert!(
            len <= slot.reserved,
            "commit {len} > reserved {}",
            slot.reserved
        );
        slot.reserved -= len;
        slot.seg.downloaded += len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    /// Every byte of `0..total` is covered by exactly one segment.
    fn assert_tiles(table: &SegmentTable, total: u64) {
        let mut segs = table.segments();
        segs.sort_by_key(|s| s.start);
        let mut next = 0;
        for s in &segs {
            assert_eq!(s.start, next, "gap or overlap at {next}: {segs:?}");
            next = s.end + 1;
        }
        assert_eq!(next, total, "segments don't reach the end: {segs:?}");
    }

    #[test]
    fn segment_math() {
        let mut s = Segment::new(100, 199);
        assert_eq!(s.len(), 100);
        assert_eq!(s.range_header(), "bytes=100-199");
        s.downloaded = 40;
        assert_eq!((s.cursor(), s.remaining()), (140, 60));
        assert_eq!(s.range_header(), "bytes=140-199");
        s.downloaded = 100;
        assert!(s.is_done());
    }

    #[test]
    fn plan_splits_evenly_and_tiles() {
        let t = SegmentTable::plan(10 * MIB + 3, 4, MIB);
        assert_eq!(t.segments().len(), 4);
        assert_tiles(&t, 10 * MIB + 3);
        let lens: Vec<_> = t.segments().iter().map(Segment::len).collect();
        assert!(lens.iter().max().unwrap() - lens.iter().min().unwrap() <= 1);
    }

    #[test]
    fn plan_respects_min_split() {
        assert_eq!(SegmentTable::plan(3 * MIB, 16, MIB).segments().len(), 3);
        assert_eq!(SegmentTable::plan(100, 8, MIB).segments().len(), 1);
        assert_tiles(&SegmentTable::plan(100, 8, MIB), 100);
        assert!(SegmentTable::plan(0, 8, MIB).is_complete());
    }

    #[test]
    fn claim_hands_out_free_segments_first() {
        let mut t = SegmentTable::plan(4 * MIB, 2, MIB);
        assert_eq!(t.claim(0), Some(0));
        assert_eq!(t.claim(1), Some(1));
        assert_eq!(
            t.segments().len(),
            2,
            "no steal while free segments existed"
        );
    }

    #[test]
    fn idle_worker_steals_half_of_largest() {
        // One 8 MiB segment owned by worker 0, which has written 2 MiB.
        let mut t = SegmentTable::plan(8 * MIB, 1, MIB);
        assert_eq!(t.claim(0), Some(0));
        let (off, len) = t.reserve(0, 2 * MIB);
        assert_eq!((off, len), (0, 2 * MIB));
        t.commit(0, 2 * MIB);

        let stolen = t.claim(1).expect("6 MiB left, worth stealing");
        let victim = t.segment(0);
        let thief = t.segment(stolen);
        assert_eq!(
            victim.end,
            5 * MIB - 1,
            "victim keeps the first 3 MiB of what's left"
        );
        assert_eq!(thief.start, 5 * MIB);
        assert_eq!(thief.end, 8 * MIB - 1);
        assert_tiles(&t, 8 * MIB);
    }

    #[test]
    fn a_range_is_receiving_until_its_connection_ends() {
        let mut t = SegmentTable::plan(4 * MIB, 2, MIB);
        let receiving = |t: &SegmentTable| -> Vec<bool> {
            t.ranges().iter().map(|range| range.is_receiving).collect()
        };
        // To have an owner is not enough: it may wait for its turn.
        t.claim(0);
        assert_eq!(receiving(&t), [false, false]);
        t.set_receiving(0, true);
        assert_eq!(receiving(&t), [true, false]);
        t.release(0);
        assert_eq!(receiving(&t), [false, false]);
        let segments: Vec<_> = t.ranges().iter().map(|range| range.segment).collect();
        assert_eq!(segments, t.segments());
    }

    #[test]
    fn steal_skips_reserved_bytes() {
        let mut t = SegmentTable::plan(8 * MIB, 1, MIB);
        t.claim(0);
        // 2 MiB is being written right now (reserved, not committed).
        let (_, len) = t.reserve(0, 2 * MIB);
        assert_eq!(len, 2 * MIB);

        let stolen = t.claim(1).unwrap();
        // Unclaimed is 6 MiB starting at 2 MiB → split at 5 MiB, never inside 0..2 MiB.
        assert_eq!(t.segment(stolen).start, 5 * MIB);
        t.commit(0, 2 * MIB);
        assert_tiles(&t, 8 * MIB);
    }

    #[test]
    fn no_steal_when_too_small() {
        let mut t = SegmentTable::plan(3 * MIB, 1, MIB);
        t.claim(0);
        let (_, len) = t.reserve(0, 2 * MIB);
        t.commit(0, len);
        // 1 MiB left: splitting would make halves under min_split.
        assert_eq!(t.claim(1), None);
    }

    #[test]
    fn claimable_says_what_claim_would_do() {
        let mut t = SegmentTable::plan(4 * MIB, 2, MIB);
        assert!(t.claimable(), "two free segments");
        t.claim(0);
        assert!(t.claimable(), "one free segment");
        t.claim(1);
        // Both taken, each 2 MiB: enough to split in two halves of 1 MiB.
        assert!(t.claimable());
        assert!(t.claim(2).is_some());
        assert!(t.claim(3).is_some());
        // Four segments of 1 MiB, all taken: nothing left to split.
        assert!(!t.claimable());
        assert_eq!(t.claim(4), None);
        // A worker lets go of its unfinished segment: there is work again.
        t.release(0);
        assert!(t.claimable());
        assert_eq!(t.claim(4), Some(0));
        // A finished file has nothing to claim.
        assert!(!SegmentTable::plan(0, 4, MIB).claimable());
    }

    #[test]
    fn reserve_clips_at_segment_end_after_steal() {
        let mut t = SegmentTable::plan(4 * MIB, 1, MIB);
        t.claim(0);
        t.claim(1).unwrap(); // splits at 2 MiB
        let (off, len) = t.reserve(0, 3 * MIB);
        assert_eq!(
            (off, len),
            (0, 2 * MIB),
            "victim may only write up to its new end"
        );
        t.commit(0, len);
        assert_eq!(
            t.reserve(0, MIB),
            (2 * MIB, 0),
            "finished segment reserves nothing"
        );
    }

    #[test]
    fn release_lets_another_worker_continue() {
        let mut t = SegmentTable::plan(4 * MIB, 1, MIB);
        t.claim(0);
        let (_, len) = t.reserve(0, MIB);
        t.commit(0, len);
        t.release(0);
        assert_eq!(t.claim(7), Some(0), "released segment is claimable again");
        assert_eq!(t.segment(0).cursor(), MIB, "progress kept");
    }

    #[test]
    fn full_run_with_steals_tiles_and_completes() {
        let total = 32 * MIB + 12_345;
        let mut t = SegmentTable::plan(total, 4, MIB);
        let mut owned: Vec<Option<SegmentIdx>> = vec![None; 6];
        // Round-robin six workers writing 300 KiB at a time; workers 4 and 5
        // only ever get work by stealing.
        let mut rounds = 0;
        while !t.is_complete() {
            rounds += 1;
            assert!(rounds < 100_000, "no progress");
            for (w, slot) in owned.iter_mut().enumerate() {
                let idx = match *slot {
                    Some(i) => i,
                    None => match t.claim(w) {
                        Some(i) => {
                            *slot = Some(i);
                            i
                        }
                        None => continue,
                    },
                };
                // Worker 0 is slow: a tenth of the others' speed.
                let want = if w == 0 { 30 * 1024 } else { 300 * 1024 };
                let (_, len) = t.reserve(idx, want);
                t.commit(idx, len);
                if t.segment(idx).is_done() {
                    *slot = None;
                }
            }
        }
        assert_tiles(&t, total);
        assert_eq!(t.downloaded(), total);
        assert!(
            t.segments().len() > 4,
            "idle workers should have stolen work"
        );
    }

    #[test]
    fn resume_rebuilds_progress() {
        let saved = vec![
            Segment {
                start: 0,
                end: 99,
                downloaded: 100,
            },
            Segment {
                start: 100,
                end: 199,
                downloaded: 30,
            },
        ];
        let mut t = SegmentTable::from_segments(&saved, 1);
        assert_eq!(t.downloaded(), 130);
        assert_eq!(t.claim(0), Some(1), "finished segment is skipped");
        assert_eq!(t.reserve(1, 1000), (130, 70));
    }
}
