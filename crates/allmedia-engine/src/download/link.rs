//! The link a download uses at the moment, its place on the host of that link,
//! and the fresh link that follows when it has expired.

use std::sync::Arc;

use allmedia_net::{
    HopCookies, HostLimiter, HostPermit, Net, NetError, NetResponse, RequestBuilder, SendOptions,
    Url,
};
use tokio::sync::watch;
use tracing::info;

#[cfg(doc)]
use super::{segment::FetchError, workers::worker};
use super::{
    segmented::Ctx,
    shared::Signal,
    waits::{changed, stopped},
};
use crate::{EngineError, SourceRequest};
#[cfg(doc)]
use crate::{ProbeInfo, traffic::Traffic};

/// One download's place on the host it fetches from. A host's connection
/// slots are shared evenly between the downloads that have a seat there
/// (see [`HostLimiter`]): each gets a connection at once, and gives up what
/// it holds beyond its share when another one waits. Dropping the seat
/// leaves the host.
#[derive(Debug)]
pub(super) struct Seat {
    limiter: HostLimiter,
    url: Url,
    party: u64,
}

impl Seat {
    pub(super) fn take(net: &Net, url: &Url) -> Result<Self, EngineError> {
        let limiter = net.limiter().clone();
        let party = limiter.join(url)?;
        Ok(Self {
            limiter,
            url: url.clone(),
            party,
        })
    }

    /// Waits for a connection slot. The permit goes to the request with
    /// [`HostPermit::offer`].
    pub(super) async fn connection(&self) -> Result<HostPermit, EngineError> {
        Ok(self.limiter.acquire_for(&self.url, self.party).await?)
    }

    /// Whether to give one connection up now, for another download on this
    /// host. `true` stands for exactly one connection, which the caller
    /// must then close.
    pub(super) fn should_yield(&self) -> bool {
        self.limiter.should_yield(&self.url, self.party)
    }

    /// Whether `url` is on the host this seat is for.
    fn is_at(&self, url: &Url) -> bool {
        self.url.host_str() == url.host_str()
            && self.url.port_or_known_default() == url.port_or_known_default()
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.limiter.leave(&self.url, self.party);
    }
}

/// A connection slot, with the seat it was given to. A slot is for one
/// host: after a fresh link moved the download elsewhere, one from the old
/// host is of no use for a request to the new one.
pub(super) struct Slot {
    pub(super) seat: Arc<Seat>,
    pub(super) permit: HostPermit,
}

/// The request connections use now. `generation` goes up on each refresh,
/// so several connections hitting the same expired link refresh it once.
pub(super) struct Current {
    pub(super) req: SourceRequest,
    pub(super) url: Url,
    /// See [`ProbeInfo::left_origin`].
    pub(super) left_origin: bool,
    /// See [`ProbeInfo::cookies`].
    pub(super) cookies: HopCookies,
    pub(super) generation: u64,
    pub(super) refreshes: u32,
    /// The `If-Range` value of range requests: the strong ETag this run's
    /// probe returned, if it returned one. Never a tag saved at an earlier
    /// pause: the server asked now may have no ETag for the file (a fresh
    /// link can lead to another host), and it answers a tag it can't
    /// confirm with the whole file. For the same reason it is dropped when
    /// a server answers it that way in mid-download ([`FetchError::Unconfirmed`]).
    pub(super) if_range: Option<String>,
    /// The download's place on the host of `url`.
    pub(super) seat: Arc<Seat>,
}

const MAX_REFRESHES: u32 = 3;

/// Waits until `worker` may send a request ([`Traffic::turn`]), and then for a
/// connection slot on the host the download fetches from. When a fresh link
/// is asked for meanwhile, it leaves that host's queue, and waits again on
/// the host of the new link. `None`: paused or aborted, or the server wants no
/// more requests and this worker [`is_served`](worker) no longer.
pub(super) async fn connection(
    ctx: &Ctx,
    worker: usize,
    is_served: bool,
    signal: &mut watch::Receiver<Signal>,
) -> Result<Option<Slot>, EngineError> {
    let mut refreshing = ctx.refreshing.subscribe();
    loop {
        // Before the slot, not with it in hand: the one whose turn it is may
        // need it.
        tokio::select! {
            biased;
            _ = stopped(signal) => return Ok(None),
            _ = ctx.shared.limits.closed(), if !is_served => return Ok(None),
            _ = ctx.shared.traffic.turn(worker) => {}
        }
        // Marked as seen before the seat is read: a refresh that starts
        // after this point ends the wait below, even if it is over by then.
        refreshing.borrow_and_update();
        // A refresh holds the lock while it asks the source for a link,
        // which can take a while. A pause doesn't sit that out.
        let seat = tokio::select! {
            biased;
            _ = stopped(signal) => return Ok(None),
            current = ctx.current.lock() => current.seat.clone(),
        };
        tokio::select! {
            biased;
            _ = stopped(signal) => return Ok(None),
            _ = ctx.shared.limits.closed(), if !is_served => return Ok(None),
            _ = changed(&mut refreshing) => {}
            permit = seat.connection() => {
                let permit = permit?;
                return Ok(Some(Slot { seat, permit }));
            }
        }
    }
}

/// Leaves `If-Range` out of the requests from now on. Returns `true` if the
/// download was stopped first: another connection can hold the lock for as
/// long as the source takes to find a fresh link.
pub(super) async fn without_if_range(ctx: &Ctx, signal: &mut watch::Receiver<Signal>) -> bool {
    tokio::select! {
        biased;
        _ = stopped(signal) => true,
        mut current = ctx.current.lock() => {
            current.if_range = None;
            false
        }
    }
}

/// Says that the source is being asked for a link, for as long as it's alive.
struct RefreshGuard<'a>(&'a watch::Sender<bool>);

impl<'a> RefreshGuard<'a> {
    fn new(refreshing: &'a watch::Sender<bool>) -> Self {
        refreshing.send_replace(true);
        Self(refreshing)
    }
}

impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

pub(super) async fn refresh(ctx: &Ctx, worker: usize, seen: u64) -> Result<(), EngineError> {
    let mut cur = ctx.current.lock().await;
    if cur.generation != seen {
        return Ok(()); // another connection already refreshed it
    }
    if cur.refreshes >= MAX_REFRESHES {
        return Err(EngineError::LinkExpired);
    }
    info!("download link expired; asking the source for a fresh one");
    // Dropped before the lock is: whoever gets the lock finds it over.
    let _refreshing = RefreshGuard::new(&ctx.refreshing);
    let fresh = ctx.source.refresh().await?;
    if !cur.seat.is_at(&fresh.url) {
        // The fresh link is on another host: the download moves there.
        cur.seat = Arc::new(Seat::take(&ctx.engine.net, &fresh.url)?);
    }
    cur.url = fresh.url.clone();
    ctx.shared.limits.ask(&fresh.url);
    cur.left_origin = false;
    cur.cookies = HopCookies::default();
    cur.req = fresh;
    cur.generation += 1;
    cur.refreshes += 1;
    // Before the lock is dropped, so nobody uses the new link out of turn.
    ctx.shared.traffic.refreshed(worker, cur.generation);
    ctx.generation.send_replace(cur.generation);
    Ok(())
}

pub(super) async fn send(
    net: &Net,
    request: RequestBuilder,
    options: &SendOptions,
) -> Result<NetResponse, NetError> {
    net.send_with(request.build()?, options).await
}
