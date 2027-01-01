//! What the connections of a download and those who hold its remote have in
//! common.

use std::sync::{Mutex, MutexGuard, atomic::AtomicU64};

use tokio::sync::watch;

use super::{
    ResumeState,
    answer::{Answer, EtagTrust, FileMeta, check_partial},
    segment::FetchError,
};
use crate::{
    Segment, SegmentTable, limits::Limits, marks::Marks, synced::Synced, traffic::Traffic,
};

pub(super) const UNKNOWN: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Signal {
    Run,
    Pause,
    /// Another connection failed for good. The rest write out what they
    /// already hold (it stays resumable) and stop; the download ends with
    /// that connection's error.
    Abort,
    /// Nothing has to be kept. Nobody waits for the disk any more, and no
    /// other signal comes after this one.
    Cancel,
}

#[derive(Debug)]
pub(super) struct Shared {
    pub(super) table: Mutex<Option<SegmentTable>>,
    /// The file as the probe saw it, and what range responses have shown
    /// about it since. Each of them is checked against this.
    pub(super) meta: Mutex<Option<FileMeta>>,
    /// Bytes written to disk.
    pub(super) downloaded: AtomicU64,
    pub(super) total: AtomicU64,
    pub(super) traffic: Traffic,
    pub(super) limits: Limits,
    pub(super) signal: watch::Sender<Signal>,
    /// Whether the table has a range another connection could take
    /// ([`SegmentTable::claimable`]), kept current by [`Shared::with_table`].
    /// A connection that waits for a host slot watches it: when the last
    /// such range is gone there is nothing left to wait for.
    pub(super) claimable: watch::Sender<bool>,
    /// The marks of what the table says is written. Only used while the
    /// table is locked, so that the two agree.
    pub(super) marks: Mutex<Marks>,
    /// What of the table is on the disk.
    pub(super) synced: Synced,
}

impl Shared {
    pub(super) fn table(&self) -> MutexGuard<'_, Option<SegmentTable>> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn with_table<R>(&self, f: impl FnOnce(&mut SegmentTable) -> R) -> R {
        let mut guard = self.table();
        let table = guard
            .as_mut()
            .expect("segment table is set before workers start");
        let result = f(table);
        // Still under the table's lock, so the two never disagree.
        let claimable = table.claimable();
        self.claimable
            .send_if_modified(|was| std::mem::replace(was, claimable) != claimable);
        result
    }

    pub(super) fn marks(&self) -> MutexGuard<'_, Marks> {
        self.marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What was written so far, whether the disk has it or not.
    pub(super) fn written(&self) -> Option<(Vec<Segment>, Marks)> {
        let table = self.table();
        let segments = table.as_ref()?.segments();
        Some((segments, self.marks().clone()))
    }

    pub(super) fn resume_state(&self) -> Option<ResumeState> {
        let meta = self.meta.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let FileMeta {
            total,
            etag,
            last_modified,
            trust,
            encoding: _,
            partial,
        } = meta?;
        // Set together with the table.
        let written = self.written()?;
        let (segments, marks) = match self.synced.is_trusted() {
            true => written,
            false => self.synced.known(),
        };
        Some(ResumeState {
            total,
            etag,
            last_modified,
            etag_varies: trust == EtagTrust::Useless,
            segments,
            as_sent: true,
            marks,
            partial,
        })
    }

    /// Whether an answer comes from the file this download started with
    /// ([`check_partial`]).
    pub(super) fn check(
        &self,
        answer: &Answer<'_>,
        expected_start: u64,
        sent_if_range: bool,
    ) -> Result<(), FetchError> {
        let mut meta = self.meta.lock().unwrap_or_else(|e| e.into_inner());
        let meta = meta
            .as_mut()
            .expect("the file is known before workers start");
        check_partial(answer, expected_start, meta, sent_if_range)
    }

    pub(super) fn signal(&self) -> Signal {
        *self.signal.borrow()
    }

    /// Has every connection stop, unless they were told to do so for good.
    pub(super) fn tell(&self, to: Signal) {
        self.signal.send_if_modified(|signal| {
            let is_open = *signal != Signal::Cancel;
            if is_open {
                *signal = to;
            }
            is_open
        });
    }

    /// Has every connection stop, if nobody has told them to yet.
    pub(super) fn abort(&self) {
        self.signal.send_if_modified(|signal| {
            let runs = *signal == Signal::Run;
            if runs {
                *signal = Signal::Abort;
            }
            runs
        });
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.signal() == Signal::Cancel
    }

    /// Resolves once nothing of the download has to be kept.
    pub(super) async fn cancelled(&self) {
        let mut signal = self.signal.subscribe();
        // An error can't come: this has the sender.
        let _ = signal.wait_for(|signal| *signal == Signal::Cancel).await;
    }

    /// What `work` gives, or `None` as soon as nothing of the download has to
    /// be kept. For questions to a disk, which may never answer. The disk goes
    /// on with what it was asked, so that must not make a file: the caller may
    /// have deleted the folder by then.
    pub(super) async fn unless_cancelled<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.cancelled() => None,
            done = work => Some(done),
        }
    }
}
