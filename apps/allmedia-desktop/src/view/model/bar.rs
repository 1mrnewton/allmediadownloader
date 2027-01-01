//! The bar of a row: its segments, and what stands in for them.

use std::sync::Arc;

use allmedia_core::JobRange;

use super::{Row, State};

/// What a row's bar shows.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::view) enum Bar {
    /// No bar at all: the row is a record.
    None,
    /// The track alone: nothing is on disk yet.
    Empty,
    /// Work is going on and there is no number for it.
    Indeterminate,
    /// The whole track in the colour of a finished download, held and then
    /// faded out: the download has just completed.
    Completed,
    /// One range from the start of the file.
    Range {
        fraction: f32,
        /// Drawn as live (transferring or finishing) or as at rest.
        moving: bool,
        /// A connection is writing at the end of the range.
        head: bool,
    },
    /// The ranges of the file that are on disk, and where more is written.
    Ranges {
        ranges: Arc<[JobRange]>,
        /// The size of the file.
        total: u64,
        /// As above.
        moving: bool,
    },
}

impl Row {
    pub(in crate::view) fn fraction(&self) -> Option<f32> {
        match self.job.total {
            Some(0) => Some(1.0),
            Some(t) => Some(self.job.downloaded as f32 / t as f32),
            None => None,
        }
    }

    /// Which bytes of the file are on disk, and its size: what a bar needs to
    /// give each range its place. The core knows no ranges of a stream, nor
    /// of what has not begun.
    pub(in crate::view) fn ranges(&self) -> Option<(&Arc<[JobRange]>, u64)> {
        if self.torrent().is_some() {
            return self.pieces.ranges();
        }
        let total = self.job.total.filter(|&total| total > 0)?;
        let ranges = self.job.details.ranges.as_ref();
        Some((ranges.filter(|ranges| !ranges.is_empty())?, total))
    }

    /// What the bar shows: the ranges on disk, and one from the start where
    /// the core has only a figure.
    pub(in crate::view) fn bar(&self) -> Bar {
        let on_disk = |moving: bool| match (self.ranges(), self.fraction()) {
            (Some((ranges, total)), _) => Some(Bar::Ranges {
                ranges: ranges.clone(),
                total,
                moving,
            }),
            (None, Some(fraction)) => Some(Bar::Range {
                fraction,
                moving,
                // Nobody writes at one place of a torrent.
                head: moving && self.connections > 0 && self.torrent().is_none(),
            }),
            (None, None) => None,
        };
        match self.state() {
            // The moment a row turns from live to record is marked on the
            // bar, once; after it a record has no bar.
            State::Done | State::Seeding if self.completing => Bar::Completed,
            State::FindingMedia | State::GettingDetails => Bar::Indeterminate,
            // How far it is stands under the bar, which shows what there is.
            State::Checking => match self.ranges() {
                Some(_) => on_disk(false).unwrap_or(Bar::Empty),
                None => Bar::Empty,
            },
            State::Downloading => on_disk(true).unwrap_or(Bar::Indeterminate),
            // One that has arrived and rests is a record too.
            _ if self.is_done() => Bar::None,
            state if state.is_at_rest() && self.job.downloaded > 0 => {
                on_disk(false).unwrap_or(Bar::Empty)
            }
            state if state.is_at_rest() => Bar::Empty,
            State::Finishing => Bar::Range {
                fraction: 1.0,
                moving: true,
                head: false,
            },
            _ => Bar::None,
        }
    }
}
