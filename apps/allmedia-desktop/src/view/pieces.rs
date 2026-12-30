//! Which pieces of a torrent are on disk, for its bar (§5.5). The core has no
//! ranges of a torrent among the numbers it tells by itself: they are asked
//! for once a second while it runs, and once when it has come to rest.

use std::sync::Arc;

use allmedia_core::{JobId, JobRange, TorrentDetails};
use gpui::Context;

use super::{
    MainView,
    model::{Downloads, Row, State},
};

/// What the core has said last.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Pieces {
    /// Of all files one after the other.
    ranges: Arc<[JobRange]>,
    length: u64,
    /// It has said that since the torrent is in the state it is in.
    is_told: bool,
}

impl Default for Pieces {
    fn default() -> Self {
        Self {
            ranges: Arc::from([]),
            length: 0,
            is_told: false,
        }
    }
}

impl Pieces {
    pub(super) fn ranges(&self) -> Option<(&Arc<[JobRange]>, u64)> {
        let is_known = !self.ranges.is_empty() && self.length > 0;
        is_known.then_some((&self.ranges, self.length))
    }

    /// The torrent does something else now.
    pub(super) fn grow_old(&mut self) {
        self.is_told = false;
    }

    /// Whether the ranges are others than before.
    fn take(&mut self, details: TorrentDetails) -> bool {
        self.is_told = true;
        let is_new = *self.ranges != *details.ranges || self.length != details.length;
        if is_new {
            (self.ranges, self.length) = (details.ranges.into(), details.length);
        }
        is_new
    }
}

impl Row {
    fn wants_pieces(&self) -> bool {
        if self.torrent().is_none() || self.is_done() {
            return false;
        }
        match self.state() {
            State::Downloading | State::Checking => true,
            _ => self.job.downloaded > 0 && !self.pieces.is_told,
        }
    }
}

impl Downloads {
    /// Notes the pieces of a torrent. Returns whether its bar has changed.
    fn take_pieces(&mut self, id: JobId, details: TorrentDetails) -> bool {
        let row = self.row_mut(id);
        row.is_some_and(|row| row.pieces.take(details))
    }
}

impl MainView {
    /// Asks for the pieces of the torrents whose bars need them, unless the
    /// core is still to answer the last time, or there is no window to draw
    /// them in.
    pub(super) fn ask_for_pieces(&mut self, cx: &mut Context<Self>) {
        let wanted = self.list.rows().iter().filter(|row| row.wants_pieces());
        let wanted: Vec<JobId> = wanted.map(|row| row.job.id).collect();
        if wanted.is_empty() || self.asking_pieces.is_some() || self.window.is_none() {
            return;
        }
        let core = self.core.clone();
        self.asking_pieces = Some(cx.spawn(async move |this, cx| {
            for id in wanted {
                // It may be gone by now.
                if let Ok(details) = core.torrent(id).await {
                    let told = this.update(cx, |this, cx| {
                        if this.list.take_pieces(id, details) {
                            cx.notify();
                        }
                    });
                    if told.is_err() {
                        return;
                    }
                }
            }
            let _ = this.update(cx, |this, _| this.asking_pieces = None);
        }));
    }
}
