//! The connections of a download: how many there are, and which range each of
//! them takes next.

use std::{io, sync::Arc};

use tokio::task::JoinSet;
use tracing::{debug, info};

use super::{
    link::connection,
    segment::{SegmentEnd, drive_segment},
    segmented::Ctx,
    shared::Signal,
    waits::{nothing_to_claim, stopped},
};
use crate::{EngineError, traffic::Traffic};

/// The connections of a download.
pub(super) struct Workers {
    pub(super) ctx: Arc<Ctx>,
    pub(super) running: JoinSet<Result<Left, EngineError>>,
    /// No two workers ever have the same number: a range belongs to one, and
    /// so does the right to ask while the others wait.
    pub(super) next_id: usize,
}

/// A worker has stopped, and nothing failed.
pub(super) struct Left {
    /// The link it had to do with last.
    generation: u64,
}

impl Workers {
    /// Downloads until every byte is there (`true`), or the download is
    /// stopped.
    pub(super) async fn fetch(&mut self) -> Result<bool, EngineError> {
        let shared = self.ctx.shared.clone();
        let mut connections = self.ctx.options.connections.max(1);
        loop {
            self.run(connections).await?;
            if shared.with_table(|t| t.is_complete()) {
                return Ok(true);
            }
            if shared.signal() != Signal::Run {
                return Ok(false);
            }
            // All have left because the server wants no more requests. The ones
            // that got data were the last.
            if let Some(e) = shared.limits.end() {
                return Err(e);
            }
            // Nobody paused, no connection failed, and bytes are missing: the
            // last connection found nothing to claim and left in the very
            // moment in which another one stepped aside for it (the server
            // wanted fewer) and had not let go of its range yet. One goes on.
            // It has nobody to step aside for, so it finishes or fails.
            debug!("no connection left before the last byte; going on with one");
            connections = 1;
        }
    }

    fn spawn(&mut self) {
        self.running.spawn(worker(self.ctx.clone(), self.next_id));
        self.next_id += 1;
    }

    /// Starts so many workers and returns when all have stopped. The first
    /// error is the download's.
    ///
    /// Workers leave when the server wants fewer connections. When there is
    /// a fresh link all of them come back: a link that expired while old
    /// connections still delivered looked like such a server, and a server
    /// that really is one says it again.
    async fn run(&mut self, connections: usize) -> Result<(), EngineError> {
        let all = self.ctx.options.connections.max(1);
        let mut fresh = self.ctx.generation.subscribe();
        for _ in 0..connections {
            self.spawn();
        }
        let mut failed = None;
        loop {
            let left = tokio::select! {
                Ok(()) = fresh.changed() => {
                    for _ in self.running.len()..all {
                        self.spawn();
                    }
                    continue;
                }
                left = self.running.join_next() => match left {
                    Some(left) => left,
                    None => return failed.map_or(Ok(()), Err),
                },
            };
            match left.unwrap_or_else(|e| Err(EngineError::Io(io::Error::other(e)))) {
                // It was still counted as running when the fresh link came.
                Ok(left) if left.generation < *self.ctx.generation.borrow() => self.spawn(),
                Ok(_) => {}
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
    }
}

/// Hands over what a worker has to itself when it stops, however it does.
struct LetGo<'a>(&'a Traffic, usize);

impl Drop for LetGo<'_> {
    fn drop(&mut self) {
        self.0.let_go(self.1);
    }
}

pub(super) async fn worker(ctx: Arc<Ctx>, id: usize) -> Result<Left, EngineError> {
    let _let_go = LetGo(&ctx.shared.traffic, id);
    let left = || {
        Ok(Left {
            generation: *ctx.generation.borrow(),
        })
    };
    let mut signal = ctx.shared.signal.subscribe();
    let mut claimable = ctx.shared.claimable.subscribe();
    let mut resting = false;
    // Whether the server still gives this one something: it goes on with the
    // next range also if the server wants no others.
    let mut is_served = false;
    loop {
        if ctx.shared.signal() != Signal::Run {
            return left();
        }
        if !is_served && ctx.shared.limits.is_closed() {
            return left();
        }
        // A connection is asked for only when there is a range to use it
        // on: a download that waits for a slot makes the others on its host
        // give one up.
        if !ctx.shared.with_table(|t| t.claimable()) {
            return left(); // nothing left worth taking
        }
        if resting {
            // Without a slot and without a range.
            tokio::select! {
                biased;
                _ = stopped(&mut signal) => continue,
                _ = nothing_to_claim(&mut claimable) => continue,
                _ = ctx.shared.limits.closed() => continue,
                _ = ctx.shared.traffic.rested(id) => resting = false,
            }
        }
        // The slot comes before the range: while this connection waits for
        // its turn on the host, the others can still take every range.
        let slot = tokio::select! {
            biased;
            // The others took the last range while this one waited (or
            // finished the file). It leaves the queue now: the download
            // must not wait for a slot it has no use for, and nobody
            // should give a connection up for it.
            _ = nothing_to_claim(&mut claimable) => continue,
            slot = connection(&ctx, id, is_served, &mut signal) => slot,
        };
        let slot = match slot {
            Ok(Some(slot)) => slot,
            Ok(None) => return left(), // paused, aborted or not wanted
            Err(e) => {
                ctx.shared.tell(Signal::Abort);
                return Err(e);
            }
        };
        let Some(idx) = ctx.shared.with_table(|t| t.claim(id)) else {
            return left(); // the others took it meanwhile
        };
        let result = drive_segment(&ctx, id, idx, slot, &mut is_served).await;
        ctx.shared.with_table(|t| t.release(idx));
        ctx.shared.traffic.let_go(id);
        match result {
            Ok(SegmentEnd::Done) => {}
            Ok(SegmentEnd::Stopped) => return left(),
            Ok(SegmentEnd::Rest) => {
                debug!(worker = id, "no answer beside other connections; resting");
                resting = true;
            }
            Ok(SegmentEnd::Shared) => {
                debug!(
                    worker = id,
                    "gave a connection to another download on this host"
                );
            }
            Ok(SegmentEnd::Yield { generation }) => {
                info!(
                    worker = id,
                    "server limits connections; continuing with fewer"
                );
                return Ok(Left { generation });
            }
            Err(e) => {
                ctx.shared.tell(Signal::Abort);
                return Err(e);
            }
        }
    }
}
