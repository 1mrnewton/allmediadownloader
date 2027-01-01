//! What a running assembly and those who watch it have in common.

use std::sync::{Mutex, MutexGuard, PoisonError};

use allmedia_engine::DownloadControl;
use allmedia_media::CancelToken;
use tokio::sync::watch;

use crate::{
    Phase, Progress, ResumeRecord,
    progress::{self, PartProgress, Steady},
    record::{PartRecord, Saved, StreamProgress},
};

#[derive(Debug)]
pub(crate) struct Shared {
    state: Mutex<State>,
    /// Raised by a pause.
    paused: watch::Sender<bool>,
    /// Raised when the parts are to stop: by a pause, and by a part that
    /// failed.
    halted: watch::Sender<bool>,
    /// Raised when nothing of the parts is to be kept.
    dropped: watch::Sender<bool>,
    /// Stops the media operation.
    cancel: CancelToken,
}

#[derive(Debug)]
struct State {
    phase: Phase,
    finished: Option<f32>,
    parts: Vec<PartState>,
    steady: Steady,
}

#[derive(Debug)]
struct PartState {
    shape: String,
    is_stream: bool,
    /// How far the part was when it last stood still.
    saved: Saved,
    /// Set while it moves.
    live: Option<Live>,
}

/// Where the numbers of a part that is downloading come from.
#[derive(Debug)]
pub(crate) enum Live {
    File(DownloadControl),
    /// A file whose size is known and which waits for its connections.
    Waiting {
        total: Option<u64>,
    },
    Stream {
        now: StreamProgress,
        /// See [`allmedia_stream::Progress::kept`].
        kept: u64,
        estimated: bool,
        /// Pieces that are on their way.
        active: usize,
    },
}

impl PartState {
    /// How far the part is, in the form that is stored.
    fn record(&self) -> Saved {
        match &self.live {
            Some(Live::File(control)) => control
                .resume_state()
                // The engine is still asking the server what the file is.
                // What was there before is there still.
                .map_or_else(|| self.saved.clone(), Saved::File),
            // Only what a run after a crash would find.
            Some(Live::Stream { now, kept, .. }) => Saved::Stream(StreamProgress {
                bytes: *kept,
                ..*now
            }),
            Some(Live::Waiting { .. }) | None => self.saved.clone(),
        }
    }

    fn progress(&self) -> PartProgress {
        if let Some(Live::File(control)) = &self.live {
            let now = control.progress();
            let ranges = control.ranges();
            if ranges.is_some() || now.downloaded > 0 {
                return PartProgress::file(now.downloaded, now.total, ranges, now.connections);
            }
        }
        if let Some(Live::Stream {
            now,
            active,
            estimated,
            ..
        }) = &self.live
        {
            return PartProgress::stream(*now, *active, *estimated);
        }
        let resting = PartProgress::resting(&self.saved, self.is_stream);
        match &self.live {
            Some(Live::Waiting { total }) if resting.total.is_none() => {
                PartProgress::file(0, *total, None, 0)
            }
            _ => resting,
        }
    }
}

impl Shared {
    /// Parts of these shapes, as the record left them or untouched.
    pub(crate) fn new(parts: Vec<(PartRecord, bool)>) -> Self {
        let parts = parts
            .into_iter()
            .map(|(PartRecord { shape, saved }, is_stream)| PartState {
                shape,
                is_stream,
                saved,
                live: None,
            })
            .collect();
        Self {
            state: Mutex::new(State {
                phase: Phase::Downloading,
                finished: None,
                parts,
                steady: Steady::default(),
            }),
            paused: watch::Sender::new(false),
            halted: watch::Sender::new(false),
            dropped: watch::Sender::new(false),
            cancel: CancelToken::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn pause(&self) {
        // Whoever sees the parts stop must find out that it was a pause.
        self.paused.send_replace(true);
        self.halt();
        self.cancel.cancel();
    }

    /// Stops everything, also what a pause still waits for.
    pub(crate) fn drop_all(&self) {
        // Whoever stops for the pause must find out what it is for.
        self.dropped.send_replace(true);
        self.pause();
    }

    /// Stops the parts.
    pub(crate) fn halt(&self) {
        self.halted.send_replace(true);
    }

    pub(crate) fn is_paused(&self) -> bool {
        *self.paused.borrow()
    }

    pub(crate) async fn paused(&self) {
        raised(self.paused.subscribe()).await;
    }

    /// Waits until the parts are to stop.
    pub(crate) async fn halted(&self) {
        raised(self.halted.subscribe()).await;
    }

    /// Waits until nothing of the parts is to be kept.
    pub(crate) async fn dropped(&self) {
        raised(self.dropped.subscribe()).await;
    }

    pub(crate) fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    pub(crate) fn saved(&self, index: usize) -> Saved {
        self.state().parts[index].saved.clone()
    }

    /// The part stands still, this far.
    pub(crate) fn stand(&self, index: usize, saved: Saved) {
        let part = &mut self.state().parts[index];
        part.saved = saved;
        part.live = None;
    }

    /// The part stands still, as far as it had come.
    pub(crate) fn stand_here(&self, index: usize) {
        let part = &mut self.state().parts[index];
        part.saved = part.record();
        part.live = None;
    }

    pub(crate) fn moves(&self, index: usize, live: Live) {
        self.state().parts[index].live = Some(live);
    }

    /// The indexes of the parts that are not complete.
    pub(crate) fn incomplete(&self) -> Vec<usize> {
        let state = self.state();
        let left =
            |(index, part): (usize, &PartState)| (!part.saved.is_complete()).then_some(index);
        state.parts.iter().enumerate().filter_map(left).collect()
    }

    /// How many pieces of a stream part are there, as far as was reported.
    pub(crate) fn pieces(&self, index: usize) -> usize {
        match self.state().parts[index].record() {
            Saved::Stream(now) => now.pieces,
            _ => 0,
        }
    }

    pub(crate) fn finishing(&self, finished: Option<f32>) {
        let mut state = self.state();
        state.phase = Phase::Finishing;
        state.finished = finished;
    }

    pub(crate) fn progress(&self) -> Progress {
        let mut state = self.state();
        let parts: Vec<PartProgress> = state.parts.iter().map(PartState::progress).collect();
        let mut all = progress::sum(&parts, state.phase, state.finished);
        state.steady.hold(&mut all);
        all
    }

    /// The size of a part, the bytes of it that are there, and whether it is
    /// a stream. A stream that is not complete tells its size itself.
    pub(crate) fn size(&self, index: usize) -> (Option<u64>, u64, bool) {
        let part = &self.state().parts[index];
        let now = part.progress();
        let is_known = !part.is_stream || part.saved.is_complete();
        let total = now.total.filter(|_| is_known);
        (total, now.downloaded, part.is_stream)
    }

    /// See [`DownloadControl::awaits_disk`]: every part that moves does.
    pub(crate) fn awaits_disk(&self) -> bool {
        let state = self.state();
        let mut moving = state.parts.iter().filter_map(|part| part.live.as_ref());
        let awaits = |live: &Live| matches!(live, Live::File(control) if control.awaits_disk());
        moving.clone().next().is_some() && moving.all(awaits)
    }

    pub(crate) fn record(&self) -> ResumeRecord {
        let state = self.state();
        let record = |part: &PartState| PartRecord {
            shape: part.shape.clone(),
            saved: part.record(),
        };
        ResumeRecord::new(state.parts.iter().map(record).collect())
    }
}

/// Resolves once the flag is raised, at once if it is.
pub(crate) async fn raised(mut flag: watch::Receiver<bool>) {
    if flag.wait_for(|raised| *raised).await.is_err() {
        // Nobody is left who could raise it.
        std::future::pending::<()>().await;
    }
}
