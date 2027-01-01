//! A download over a single connection, from a server that sends no ranges or
//! doesn't say how long the file is.

use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use allmedia_net::StatusCode;
use tracing::{debug, info, warn};

#[cfg(doc)]
use super::run;
use super::{
    DownloadRequest, Engine, Outcome,
    finish::finish,
    link::{Seat, send},
    partial::{discard, is_there, open_part_file},
    segment::{FLUSH_EVERY, PIECE},
    shared::{Shared, UNKNOWN},
    waits::{asked_wait, retry_wait, stopped, wait_or_stop},
};
use crate::{
    EngineError, ProbeInfo, RateShare, SourceRequest,
    error::PartFileGone,
    file::PartFile,
    limits::long_wait,
    probe::{self, Target},
    room,
    traffic::MAX_REPEATS,
    watch::Watch,
};

pub(super) async fn run_single(
    engine: &Engine,
    request: &DownloadRequest,
    req: SourceRequest,
    info: &ProbeInfo,
    part_path: &Path,
    shared: &Arc<Shared>,
    // The partial file, for as long as it has to be locked. The same one for
    // every attempt. What the last one has written is of no use to the next,
    // which starts from zero.
    held: &mut Option<PartFile>,
) -> Result<Outcome, EngineError> {
    let opts = &request.options;
    // A partial file that is there before the first attempt was reserved
    // for this download, or is its own from an earlier run.
    let Some(reserved) = shared.unless_cancelled(is_there(part_path)).await else {
        return Ok(Outcome::Paused(None));
    };
    // One connection, and it is never given up for another download: with
    // no ranges that would throw away everything received so far.
    let seat = Seat::take(&engine.net, &info.url)?;
    let global = engine.global_limit.share();
    // Every failure here counts, also one after many bytes: without ranges
    // a retry starts from zero, so no attempt builds on the one before.
    let mut failures = 0;
    // Refusals in a row, which are no failures yet: the server may still be
    // counting the connection of the probe, or the one that broke.
    let mut refusals = 0;
    // All bytes of the attempts so far.
    let mut received = 0;
    loop {
        let attempt = Attempt {
            engine,
            request,
            req: &req,
            info,
            shared,
            part_path,
            seat: &seat,
            global: &global,
            held,
        };
        let error = match single_attempt(attempt).await {
            Ok(outcome) => {
                // Wherever the pause met the attempt, also before it had an
                // answer: what an earlier one left can't be resumed.
                if matches!(outcome, Outcome::Paused(_)) {
                    discard(shared, held, reserved);
                }
                return Ok(outcome);
            }
            Err(e) => e,
        };
        let refused = matches!(
            &error,
            EngineError::Net(e) if e.status() == Some(StatusCode::FORBIDDEN)
        );
        if refused {
            if refusals == MAX_REPEATS {
                return Err(EngineError::LinkExpired);
            }
            refusals += 1;
            debug!(refusals, "refused with nobody else at work");
            if wait_or_stop(shared, retry_wait(opts.retry_delay, refusals)).await {
                discard(shared, held, reserved);
                return Ok(Outcome::Paused(None));
            }
            continue;
        }
        refusals = 0;
        if matches!(error, EngineError::DiskFull { .. }) {
            // It can't be resumed, and the disk needs the room.
            discard(shared, held, reserved);
            return Err(error);
        }
        let has_closed = matches!(
            &error,
            EngineError::Net(e) if long_wait(&engine.net, e).is_some()
        );
        if !error.is_transient() || has_closed || failures >= opts.max_retries {
            return Err(error);
        }
        if !error.is_overloaded() {
            // It did get something, though that is thrown away now.
            received += shared.downloaded.load(Ordering::Relaxed);
        } else if shared.limits.is_over(received) {
            return Err(error);
        }
        // No ranges: the only way to retry is from the start.
        failures += 1;
        warn!(%error, failures, "download failed, restarting from zero");
        shared.downloaded.store(0, Ordering::Relaxed);
        let wait = retry_wait(opts.retry_delay, failures).max(asked_wait(&error));
        if wait_or_stop(shared, wait).await {
            discard(shared, held, reserved);
            return Ok(Outcome::Paused(None));
        }
    }
}

/// What one try of a single-connection download works with.
struct Attempt<'a> {
    engine: &'a Engine,
    request: &'a DownloadRequest,
    req: &'a SourceRequest,
    info: &'a ProbeInfo,
    shared: &'a Arc<Shared>,
    part_path: &'a Path,
    seat: &'a Seat,
    /// This download's part of the engine-wide speed limit.
    global: &'a RateShare,
    /// Gets the partial file as soon as it is open. The caller discards it
    /// when the attempt ends with a pause.
    held: &'a mut Option<PartFile>,
}

async fn single_attempt(attempt: Attempt<'_>) -> Result<Outcome, EngineError> {
    let Attempt {
        engine,
        request,
        req,
        info,
        shared,
        part_path,
        seat,
        global,
        held,
    } = attempt;
    let net = &engine.net;
    let mut signal = shared.signal.subscribe();
    let permit = tokio::select! {
        biased;
        _ = stopped(&mut signal) => return Ok(Outcome::Paused(None)),
        permit = seat.connection() => permit?,
    };
    let to = Target {
        url: &info.url,
        left_origin: info.left_origin,
        cookies: &info.cookies,
    };
    let (builder, options) = probe::build(net, req, to, None);
    let mut connection = (shared.traffic.ask(0, 0)).expect("it has nobody to wait for");
    let sent = tokio::select! {
        biased;
        _ = stopped(&mut signal) => return Ok(Outcome::Paused(None)),
        sent = permit.offer(send(net, builder, &options)) => sent,
    };
    let mut res = sent.map_err(|e| {
        // No `Source::refresh` here: without ranges there's nothing to
        // continue, so an expired link just fails this attempt. Whether a
        // 403 is one takes another look.
        if e.is_link_expired() && e.status() != Some(StatusCode::FORBIDDEN) {
            EngineError::LinkExpired
        } else {
            EngineError::from(e)
        }
    })?;
    EngineError::no_content(res.status())?;
    if let Some(total) = res.content_length() {
        shared.total.store(total, Ordering::Relaxed);
    }
    // From this answer and not the probe's: its bytes are the file.
    let packed = probe::info_from_response(&res).packed;

    let expected = shared.total.load(Ordering::Relaxed);
    if expected != UNKNOWN {
        let look = room::check(part_path.to_owned(), expected, expected);
        let Some(has_room) = shared.unless_cancelled(look).await else {
            return Ok(Outcome::Paused(None));
        };
        has_room?;
    }
    let file = match held.as_ref() {
        // Not opened anew: another file can be there by now.
        Some(file) => file.clone(),
        None => held.insert(open_part_file(part_path).await?).clone(),
    };
    let empty = file.blocking(|file| {
        let is_in_place = !matches!(file.is_in_place(false), Ok(false));
        file.clear().map(|()| is_in_place)
    });
    let Some(is_in_place) = shared.unless_cancelled(empty).await else {
        return Ok(Outcome::Paused(None));
    };
    if !is_in_place? {
        return Err(PartFileGone::error(part_path).into());
    }
    let write = async |offset: u64, data: Vec<u8>| {
        let end = offset + data.len() as u64;
        let missing = match expected {
            UNKNOWN => end,
            total => total.max(end),
        } - offset;
        file.write_at(offset, data)
            .await
            .map_err(|e| room::write_error(e, part_path, missing))
    };
    let mut offset = 0u64;
    // `false`: stopped.
    let receive = async {
        let mut buf = Vec::with_capacity(request.options.write_buffer);
        let mut flushed = Instant::now();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = stopped(&mut signal) => return Ok(false),
                chunk = res.chunk() => chunk.map_err(EngineError::from)?,
            };
            let Some(mut chunk) = chunk else {
                break;
            };
            connection.received();
            while !chunk.is_empty() {
                let piece = chunk.split_to(chunk.len().min(PIECE));
                let n = piece.len() as u64;
                buf.extend_from_slice(&piece);
                let limits =
                    async { tokio::join!(global.consume(n), request.options.limit.consume(n)) };
                tokio::select! {
                    biased;
                    _ = stopped(&mut signal) => return Ok(false),
                    _ = limits => {}
                }
                if buf.len() >= request.options.write_buffer || flushed.elapsed() >= FLUSH_EVERY {
                    let len = buf.len() as u64;
                    write(offset, std::mem::take(&mut buf)).await?;
                    offset += len;
                    shared.downloaded.store(offset, Ordering::Relaxed);
                    flushed = Instant::now();
                }
            }
        }
        if !buf.is_empty() {
            let len = buf.len() as u64;
            write(offset, buf).await?;
            offset += len;
            shared.downloaded.store(offset, Ordering::Relaxed);
        }
        Ok::<_, EngineError>(true)
    };
    let mut watch = Watch::new(&file, true);
    let complete = tokio::select! {
        biased;
        () = shared.cancelled() => false,
        received = receive => received?,
        () = watch.gone(request.options.sync_every) => {
            return Err(PartFileGone::error(part_path).into());
        }
    };
    if !complete {
        return Ok(Outcome::Paused(None));
    }

    if expected != UNKNOWN && offset != expected {
        return Err(EngineError::protocol(format!(
            "got {offset} bytes, server promised {expected}"
        )));
    }
    shared.total.store(offset, Ordering::Relaxed);
    tokio::select! {
        biased;
        synced = file.blocking(PartFile::sync) => {
            synced.map_err(|e| room::write_error(e, part_path, 0))?;
        }
        () = shared.cancelled() => return Ok(Outcome::Paused(None)),
    }
    let path = finish(request, file, held, packed).await?;
    info!(path = %path.display(), bytes = offset, "download complete");
    Ok(Outcome::Completed {
        path,
        bytes: offset,
    })
}
