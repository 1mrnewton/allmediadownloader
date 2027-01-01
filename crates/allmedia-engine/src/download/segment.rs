//! The work of one connection on one range: it asks for the range, checks the
//! answer, writes what comes in, and knows what to do when nothing does.

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use allmedia_net::{StatusCode, header};
use tracing::{debug, info, warn};

use super::{
    answer::Answer,
    link::{Slot, connection, refresh, send, without_if_range},
    segmented::Ctx,
    shared::Shared,
    waits::{asked_wait, asking_for_a_link, retry_wait, stopped, wait_or_stop},
};
#[cfg(doc)]
use super::{
    answer::{Compared, check_partial},
    workers::worker,
};
use crate::{
    EngineError, SegmentIdx,
    error::nameless,
    limits::long_wait,
    probe::{self, Target},
    room,
    traffic::{Doubt, Refusal, Refused, Unanswered},
};
#[cfg(doc)]
use crate::{limits::Limits, traffic::Traffic};

/// A connection writes what it has received at least this often, however
/// little it is. Progress counts written bytes: under a speed limit a
/// connection can take seconds to fill its write buffer, and a download
/// would look stalled and then jump.
pub(super) const FLUSH_EVERY: Duration = Duration::from_millis(250);

/// What arrives is passed through the speed limits in pieces of this size.
/// The HTTP layer hands over up to 400 KiB at once when the server is faster
/// than the limit. Taken as one, that would count when the last byte of it is
/// earned: seconds without progress under a low limit, and then a jump.
pub(super) const PIECE: usize = 16 * 1024;

/// How often a connection that is waiting (for its next chunk, or for the
/// speed limit) looks whether another download on its host waits for its
/// share, and whether it holds bytes that should be written. One that is not
/// waiting looks after every chunk.
const YIELD_CHECK: Duration = Duration::from_millis(250);

pub(super) enum SegmentEnd {
    /// This segment has nothing left (finished, or its end moved by a steal).
    Done,
    /// Paused or aborted. Or there was nothing to do but to send a request,
    /// and the server wants none ([`Limits::is_closed`]).
    Stopped,
    /// The server refused another connection (429, 503, or 403 for the link
    /// the others use) while others are still downloading. This connection
    /// steps aside for as long as the link lasts; the rest carry on and take
    /// over its range. Or it wants to be left alone for longer than can be sat
    /// out, and this connection asks no more, whether there are others or not.
    Yield {
        /// The link that was refused.
        generation: u64,
    },
    /// No answer came, and other connections are at work or try the same. This
    /// one leaves the range to them and rests ([`Traffic::rested`]).
    Rest,
    /// The connection was given to another download on the same host, which
    /// was waiting for its share. The range stays claimable; this
    /// connection comes back when the host has a slot for it again.
    Shared,
}

#[derive(Debug)]
pub(super) enum FetchError {
    /// The server says that the link is no good any more (401, 410).
    Expired { generation: u64 },
    /// The server answered 403: an expired link, or one connection too many.
    Refused(Refused),
    /// The server answered `If-Range` with the whole file, but nothing it
    /// said about that file differs from ours: it has no ETag for it, or it
    /// doesn't compare. Not a changed file; ask again without `If-Range`.
    Unconfirmed,
    /// The answer has another ETag than the first one, and nothing shows yet
    /// whether the file changed or the server sends another one every time.
    /// Asking again tells ([`Compared::Unsure`]).
    AnotherEtag(String),
    Other {
        error: EngineError,
        /// Nothing of a body arrived, and no status said why: the connection
        /// was refused, broke off or stayed silent.
        unanswered: bool,
    },
}

impl From<EngineError> for FetchError {
    fn from(e: EngineError) -> Self {
        Self::Other {
            error: e,
            unanswered: false,
        }
    }
}

/// Downloads one segment to the end, retrying transient failures and
/// refreshing an expired link. `slot` is the host slot for the first
/// request; a retry waits for one of its own.
pub(super) async fn drive_segment(
    ctx: &Ctx,
    worker: usize,
    idx: SegmentIdx,
    slot: Slot,
    is_served: &mut bool,
) -> Result<SegmentEnd, EngineError> {
    let mut slot = Some(slot);
    let cursor = || ctx.shared.with_table(|t| t.segment(idx).cursor());
    // Failures in a row. A failure after the segment moved forward is a
    // first failure again: a link that breaks every few hundred kilobytes
    // still gets the whole file, however long it is.
    let mut failures = 0;
    let mut cursor_at_failure = cursor();
    let mut signal = ctx.shared.signal.subscribe();
    let mut asked_about_etag = false;
    // Whether the HTTP layer may repeat a request that gets no answer. It
    // keeps its slot and its range for that time, which is right when there is
    // nobody else. Before that is known, the first failure is wanted at once.
    let mut patient = !ctx.side_by_side;
    loop {
        let generation = *ctx.generation.borrow();
        let fetched = fetch_segment(ctx, worker, idx, slot.take(), patient, is_served).await;
        if let Err(FetchError::Refused(_) | FetchError::Other { .. }) = fetched {
            *is_served = false;
        }
        let expired = match fetched {
            Ok(end) => return Ok(end),
            Err(FetchError::Expired { generation }) => generation,
            Err(FetchError::Refused(refused)) => {
                // Can wait for the answers to other requests. A pause
                // doesn't sit that out.
                let refusal = tokio::select! {
                    biased;
                    _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                    refusal = ctx.shared.traffic.judge(refused) => refusal,
                };
                let Refused { generation, .. } = refused;
                let repeats = match refusal {
                    Refusal::Cap => return Ok(SegmentEnd::Yield { generation }),
                    Refusal::Doubtful { repeats } => repeats,
                };
                match ctx.shared.traffic.doubt(worker, generation, repeats) {
                    Doubt::Repeat(n) => {
                        debug!(segment = idx, n, "refused with nobody else at work");
                        let wait = retry_wait(ctx.options.retry_delay, n);
                        if wait_or_stop(&ctx.shared, wait).await {
                            return Ok(SegmentEnd::Stopped);
                        }
                        continue;
                    }
                    // The next request waits for its turn.
                    Doubt::Wait => continue,
                    Doubt::Over => generation,
                }
            }
            // Can't loop: the next request goes out without `If-Range`, and
            // only an answer to that header ends here.
            Err(FetchError::Unconfirmed) => {
                info!("server can't confirm the ETag; range requests go on without If-Range");
                if without_if_range(ctx, &mut signal).await {
                    return Ok(SegmentEnd::Stopped);
                }
                continue;
            }
            // Not again: two answers with the other ETag are what a changed
            // file looks like.
            Err(FetchError::AnotherEtag(what)) if asked_about_etag => {
                return Err(EngineError::file_changed(what));
            }
            Err(FetchError::AnotherEtag(_)) => {
                asked_about_etag = true;
                if without_if_range(ctx, &mut signal).await {
                    return Ok(SegmentEnd::Stopped);
                }
                continue;
            }
            Err(FetchError::Other {
                error: e,
                unanswered,
            }) if e.is_transient() => {
                if unanswered {
                    let wait = |times| retry_wait(ctx.options.retry_delay, times);
                    let next = tokio::select! {
                        biased;
                        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                        next = ctx.shared.traffic.unanswered(worker, wait) => next,
                    };
                    if next == Unanswered::Rest {
                        return Ok(SegmentEnd::Rest);
                    }
                    if !patient {
                        // Not one of the failures that are counted: each of
                        // those is several for the HTTP layer. And a short
                        // wait, because the server may only have to notice
                        // that our last connection is closed.
                        patient = true;
                        debug!(segment = idx, error = %e, "no answer, and nobody else at work");
                        if wait_or_stop(&ctx.shared, wait(1) / 8).await {
                            return Ok(SegmentEnd::Stopped);
                        }
                        continue;
                    }
                }
                // If the server caps connections per client, use fewer
                // instead of failing. Only when another connection is making
                // progress; otherwise this is the only way forward, so retry.
                let mut wait = Duration::ZERO;
                if e.is_overloaded() {
                    let others = tokio::select! {
                        biased;
                        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                        others = ctx.shared.traffic.others_receive() => others,
                    };
                    if others {
                        return Ok(SegmentEnd::Yield { generation });
                    }
                    // One goes on asking for all of them.
                    let rest = |times| retry_wait(ctx.options.retry_delay, times);
                    let next = tokio::select! {
                        biased;
                        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                        next = ctx.shared.traffic.unanswered(worker, rest) => next,
                    };
                    if next == Unanswered::Rest {
                        return Ok(SegmentEnd::Rest);
                    }
                    let downloaded = ctx.shared.downloaded.load(Ordering::Relaxed);
                    if ctx.shared.limits.is_over(downloaded) {
                        return Err(e);
                    }
                    wait = asked_wait(&e);
                }
                let now = cursor();
                if now > cursor_at_failure {
                    failures = 0;
                    patient = !ctx.side_by_side;
                }
                cursor_at_failure = now;
                if failures >= ctx.options.max_retries {
                    return Err(e);
                }
                failures += 1;
                let wait = wait.max(retry_wait(ctx.options.retry_delay, failures));
                warn!(segment = idx, error = %e, failures, "connection failed, retrying");
                if wait_or_stop(&ctx.shared, wait).await {
                    return Ok(SegmentEnd::Stopped);
                }
                continue;
            }
            Err(FetchError::Other { error, .. }) => return Err(error),
        };
        // Asking the source can take a while. A pause ends it.
        tokio::select! {
            biased;
            _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
            refreshed = refresh(ctx, worker, expired) => refreshed?,
        }
    }
}

async fn fetch_segment(
    ctx: &Ctx,
    worker: usize,
    idx: SegmentIdx,
    mut slot: Option<Slot>,
    // Whether the HTTP layer repeats the request if no answer comes.
    patient: bool,
    // See [`worker`].
    is_served: &mut bool,
) -> Result<SegmentEnd, FetchError> {
    if ctx.shared.with_table(|t| t.segment(idx).is_done()) {
        return Ok(SegmentEnd::Done);
    }
    let mut signal = ctx.shared.signal.subscribe();
    let mut refreshing = ctx.refreshing.subscribe();
    let mut check = tokio::time::interval(YIELD_CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The link and a slot on its host, as one: the slot has to be from the
    // seat that belongs to the link the request goes to. A slot that was
    // waited for on a host the download has left since (a refresh can come
    // between the grant and here) is given back, and the wait starts again
    // where the download is now. Otherwise the request would take a slot
    // of the new host that isn't counted as this download's.
    let (req, (url, left_origin, cookies), generation, if_range, mut connection, slot) = loop {
        // From here to the end of the round the slot is held; a round that
        // doesn't end in a request gives it back.
        let held = match slot.take() {
            Some(held) => held,
            None => match connection(ctx, worker, *is_served, &mut signal).await? {
                Some(slot) => slot,
                None => return Ok(SegmentEnd::Stopped),
            },
        };
        // A connection given up while its bytes waited for the speed limit
        // left them unearned. The next one doesn't fetch more on top of
        // that: with downloads taking turns the limit would not hold.
        let earned = async { tokio::join!(ctx.global.consume(0), ctx.options.limit.consume(0)) };
        tokio::pin!(earned);
        loop {
            tokio::select! {
                biased;
                _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
                _ = &mut earned => break,
                // See below.
                _ = asking_for_a_link(&mut refreshing) => break,
                _ = check.tick() => {
                    if held.seat.should_yield() {
                        return Ok(SegmentEnd::Shared);
                    }
                }
            }
        }
        let cur = tokio::select! {
            biased;
            _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
            cur = ctx.current.lock() => cur,
            // The lock is taken for as long as the source is asked for a
            // fresh link. The slot is not kept for that long: the source
            // may need one on this very host, and if this download held
            // them all, the two would wait for each other for ever.
            _ = asking_for_a_link(&mut refreshing) => continue,
        };
        if !Arc::ptr_eq(&held.seat, &cur.seat) {
            continue;
        }
        if !*is_served && ctx.shared.limits.is_closed() {
            return Ok(SegmentEnd::Stopped);
        }
        // Counted from here on. If it is another one's turn by now, the slot
        // is given back as well.
        if let Some(connection) = ctx.shared.traffic.ask(cur.generation, worker) {
            break (
                cur.req.clone(),
                (cur.url.clone(), cur.left_origin, cur.cookies.clone()),
                cur.generation,
                cur.if_range.clone(),
                connection,
                held,
            );
        }
    };
    let Slot { seat, permit } = slot;
    // Read after the wait: another connection may have taken the end of
    // this range meanwhile.
    let seg = ctx.shared.with_table(|t| t.segment(idx));
    if seg.is_done() {
        return Ok(SegmentEnd::Done);
    }

    let net = &ctx.engine.net;
    let range = seg.range_header();
    // `If-Range` tells the server which version we hold pieces of. If it has
    // another one it answers 200 with the whole file instead of a range from
    // the wrong file.
    let to = Target {
        url: &url,
        left_origin,
        cookies: &cookies,
    };
    let (mut builder, mut options) = probe::build(net, &req, to, Some(&range));
    if ctx.side_by_side {
        options = options.file_part();
    }
    if !patient {
        options = options.no_reconnect();
    }
    if let Some(tag) = &if_range {
        builder = builder.header(header::IF_RANGE, tag);
    }
    // Connecting, TLS and the HTTP layer's own retries can take a while, so
    // pause must be able to interrupt them, not only the body transfer.
    let sent = tokio::select! {
        biased;
        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
        sent = permit.offer(send(net, builder, &options)) => sent,
    };
    let mut res = match sent {
        Ok(res) => res,
        Err(e) if e.status() == Some(StatusCode::FORBIDDEN) => {
            return Err(FetchError::Refused(connection.refused()));
        }
        Err(e) if e.is_link_expired() => return Err(FetchError::Expired { generation }),
        Err(e) => {
            if let Some(wait) = long_wait(net, &e) {
                info!(status = ?e.status(), ?wait, "server wants to be left alone for a while");
                ctx.shared.limits.close(&url, nameless(e), wait);
                return Ok(SegmentEnd::Yield { generation });
            }
            return Err(FetchError::Other {
                unanswered: e.status().is_none(),
                error: e.into(),
            });
        }
    };
    *is_served = true;
    // Before a single byte of the body is read: is this still our file?
    let answer = Answer::of(&res);
    ctx.shared
        .check(&answer, seg.cursor(), if_range.is_some())?;
    debug!(segment = idx, %range, "connection open");

    let mut buf = Vec::with_capacity(ctx.options.write_buffer);
    let mut flushed = Instant::now();
    // A connection is not given up before it has brought something: with a
    // server that takes longer to start than a turn lasts, downloads that
    // take turns would only ever open connections.
    let mut delivered = false;
    let mut receiving = None;
    'transfer: loop {
        let chunk = loop {
            tokio::select! {
                biased;
                _ = stopped(&mut signal) => {
                    flush(ctx, idx, &mut buf).await?;
                    return Ok(SegmentEnd::Stopped);
                }
                chunk = res.chunk() => break chunk,
                _ = check.tick(), if delivered => {
                    if seat.should_yield() {
                        break 'transfer;
                    }
                    if flushed.elapsed() >= FLUSH_EVERY {
                        if flush(ctx, idx, &mut buf).await? {
                            return Ok(SegmentEnd::Done);
                        }
                        flushed = Instant::now();
                    }
                }
            }
        };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(e) => {
                // The connection broke. What it delivered so far is good
                // data from a checked response: keep it, so the retry starts
                // after it and counts as progress.
                if flush(ctx, idx, &mut buf).await? {
                    return Ok(SegmentEnd::Done);
                }
                return Err(FetchError::Other {
                    error: e.into(),
                    unanswered: !delivered,
                });
            }
        };
        let Some(mut chunk) = chunk else {
            let reached_end = flush(ctx, idx, &mut buf).await?;
            if reached_end || ctx.shared.with_table(|t| t.segment(idx).is_done()) {
                return Ok(SegmentEnd::Done);
            }
            return Err(FetchError::Other {
                error: EngineError::protocol("connection closed before the range was complete"),
                unanswered: !delivered,
            });
        };

        // The bytes are here. What is left is to wait until the speed
        // limits allow them, and neither a pause nor another download has
        // to sit that out: everything received is kept and goes on the
        // books of both limits, so whatever comes next waits for it.
        delivered = true;
        connection.received();
        receiving.get_or_insert_with(|| Receiving::new(&ctx.shared, idx));
        let book = |bytes: usize| {
            ctx.global.book(bytes as u64);
            ctx.options.limit.book(bytes as u64);
        };
        while !chunk.is_empty() {
            let piece = chunk.split_to(chunk.len().min(PIECE));
            let n = piece.len() as u64;
            let limits =
                async { tokio::join!(ctx.global.consume(n), ctx.options.limit.consume(n)) };
            tokio::pin!(limits);
            loop {
                tokio::select! {
                    biased;
                    _ = stopped(&mut signal) => {
                        book(chunk.len());
                        buf.extend_from_slice(&piece);
                        buf.extend_from_slice(&chunk);
                        flush(ctx, idx, &mut buf).await?;
                        return Ok(SegmentEnd::Stopped);
                    }
                    _ = &mut limits => break,
                    _ = check.tick() => {
                        if seat.should_yield() {
                            book(chunk.len());
                            buf.extend_from_slice(&piece);
                            buf.extend_from_slice(&chunk);
                            break 'transfer;
                        }
                        // What was earned before doesn't wait with this
                        // piece.
                        if flushed.elapsed() >= FLUSH_EVERY {
                            if flush(ctx, idx, &mut buf).await? {
                                book(chunk.len());
                                return Ok(SegmentEnd::Done);
                            }
                            flushed = Instant::now();
                        }
                    }
                }
            }
            buf.extend_from_slice(&piece);
            if buf.len() >= ctx.options.write_buffer || flushed.elapsed() >= FLUSH_EVERY {
                if flush(ctx, idx, &mut buf).await? {
                    book(chunk.len());
                    return Ok(SegmentEnd::Done);
                }
                flushed = Instant::now();
            }
        }
        if seat.should_yield() {
            break 'transfer;
        }
    }

    // Another download on this host waits for its share. Closing the
    // connection first frees the slot without delay; what arrived is
    // written, and the rest of the range stays claimable. The connection is
    // no longer counted from the moment it is closed: by the time its last
    // bytes are written another download may be using the slot.
    drop(res);
    drop(connection);
    drop(receiving);
    if flush(ctx, idx, &mut buf).await? {
        return Ok(SegmentEnd::Done);
    }
    Ok(SegmentEnd::Shared)
}

/// Marks a segment as receiving, for as long as it's alive.
struct Receiving<'a> {
    shared: &'a Shared,
    idx: SegmentIdx,
}

impl<'a> Receiving<'a> {
    fn new(shared: &'a Shared, idx: SegmentIdx) -> Self {
        let receiving = Self { shared, idx };
        receiving.mark(true);
        receiving
    }

    /// Not through [`Shared::with_table`]: it changes nothing about what can
    /// be claimed.
    fn mark(&self, is_receiving: bool) {
        if let Some(table) = self.shared.table().as_mut() {
            table.set_receiving(self.idx, is_receiving);
        }
    }
}

impl Drop for Receiving<'_> {
    fn drop(&mut self) {
        self.mark(false);
    }
}

/// Writes the buffer at the segment's cursor. Returns `true` when the
/// segment is finished (possibly because a steal moved its end forward of
/// the data we had). Does nothing if the download was cancelled.
async fn flush(ctx: &Ctx, idx: SegmentIdx, buf: &mut Vec<u8>) -> Result<bool, EngineError> {
    if ctx.shared.is_cancelled() {
        return Ok(false);
    }
    if buf.is_empty() {
        return Ok(ctx.shared.with_table(|t| t.segment(idx).is_done()));
    }
    let want = buf.len() as u64;
    let (offset, len) = ctx.shared.with_table(|t| t.reserve(idx, want));
    if len > 0 {
        let data = &buf[..len as usize];
        let written = tokio::select! {
            biased;
            written = ctx.file.write_at(offset, data.to_vec()) => written,
            () = ctx.shared.cancelled() => return Ok(false),
        };
        if let Err(e) = written {
            ctx.shared.with_table(|t| t.release(idx));
            let written = ctx.shared.downloaded.load(Ordering::Relaxed);
            let missing = ctx.total.saturating_sub(written);
            return Err(room::write_error(e, ctx.file.path(), missing));
        }
        ctx.shared.with_table(|t| {
            t.commit(idx, len);
            ctx.shared.marks().note(ctx.total, offset, data);
        });
        ctx.shared.downloaded.fetch_add(len, Ordering::Relaxed);
    }
    buf.clear();
    Ok(len < want || ctx.shared.with_table(|t| t.segment(idx).is_done()))
}
