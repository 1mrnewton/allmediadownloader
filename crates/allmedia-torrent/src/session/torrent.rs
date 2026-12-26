//! The task that owns a torrent. All that is known about it is in here, and
//! everybody else sends it news.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};
use tracing::debug;

use super::addresses::{Addresses, PeerSource, usable};
use super::bans::Bans;
use super::config::{SeedLimit, Timing, TorrentRequest};
use super::disk::{Disk, Done, Interest, Places};
use super::handle::{Command, TorrentState, TorrentStats};
use super::listener::{Arrival, OFFERED, Place};
use super::saved::Saved;
use super::swarm::{Counters, Gone, Link, Newcomer, Rules, Swarm, Why};
use super::trackers::{self, Report, TrackerList, Wish};
use super::wire::{self, FromPeer, NoPeer};
use super::{Error, Throttle};
use crate::peer::{Bitfield, Handshake};
use crate::peer_id::random_bytes;
use crate::picker::{PeerKey, Priority};
use crate::storage::{self, Selection};
use crate::tracker::{Announcer, Progress};
use crate::{Info, PeerId};

/// How often the time is looked at.
const TICK: Duration = Duration::from_millis(250);

/// News from peers that wait to be read. Each has 32 KiB at most.
const EVENTS: usize = 64;

/// Packets that wait for one socket.
const PACKETS: usize = 8;

/// How many addresses are dialled at the same time.
const MOST_DIALS: usize = 20;

/// With fewer peers than this, and nobody left to dial, trackers are asked
/// for more as soon as they allow it.
const FEW_PEERS: usize = 10;

/// While it still needs peers to download from, a torrent keeps one of so
/// many places free of those that connect to us. They can be anybody.
const KEPT_FREE: usize = 4;

/// A new address may take the place of a useless peer so often.
const EVICT_EVERY: Duration = Duration::from_secs(10);

/// What all torrents of a session share.
#[derive(Debug, Clone)]
pub(super) struct Shared {
    pub(super) peer_id: PeerId,
    pub(super) port: u16,
    pub(super) connections: Arc<Semaphore>,
    pub(super) bans: Arc<Bans>,
    pub(super) disk: Places,
    pub(super) max_peers: usize,
    pub(super) max_peers_per_ip: usize,
    pub(super) disk_queue: usize,
    pub(super) timing: Timing,
}

/// The ends of the channels that belong to the owner.
pub(super) struct Channels {
    pub(super) commands: mpsc::Receiver<Command>,
    pub(super) arrivals: mpsc::Receiver<Arrival>,
    pub(super) stats: watch::Sender<TorrentStats>,
    pub(super) last_state: Arc<OnceLock<Vec<u8>>>,
}

/// What the special jobs of the disk give.
enum Special {
    /// The files were looked through.
    Checked(u64, Result<Found, storage::Error>),
    /// The first of the waiting selections was taken over, or not.
    Selected(Result<Bitfield, storage::Error>),
    /// The files were flushed.
    Synced(Result<(), storage::Error>),
    /// Nobody waits for the result here.
    Nothing,
}

struct Found {
    have: Bitfield,
    /// The pieces that the chosen files need.
    wanted: Bitfield,
}

/// A check that is under way. Dropping this breaks it off.
struct Check {
    /// Which one, so that an older one is not taken for it.
    number: u64,
    /// The files that were chosen when it began.
    files: Vec<Priority>,
    progress: Arc<[AtomicU32; 2]>,
    cancel: Arc<AtomicBool>,
    /// Goes after `cancel` is set.
    _interest: Interest,
}

impl Drop for Check {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

enum Phase {
    Checking(Check),
    /// Connected to peers, to download or to seed.
    Active,
    Paused,
    Failed(Error),
}

/// Files that somebody has chosen and the storage does not know about yet.
struct Choice {
    files: Vec<Priority>,
    answer: oneshot::Sender<Result<(), Error>>,
}

type Dialled = (
    SocketAddr,
    OwnedSemaphorePermit,
    Result<(TcpStream, Handshake), NoPeer>,
);

/// The state of one torrent.
pub(super) struct Torrent {
    info: Info,
    shared: Shared,
    place: Place,
    channels: Channels,
    phase: Phase,
    started: Instant,

    files: Vec<Priority>,
    choices: VecDeque<Choice>,
    is_sequential: bool,
    down: Option<Arc<dyn Throttle>>,
    up: Option<Arc<dyn Throttle>>,
    seed_limit: SeedLimit,
    upload_slots: usize,

    disk: Disk<Special>,
    checks: u64,
    /// What an earlier run knew. It holds until the storage has heard of it,
    /// in the first check.
    saved: Vec<u8>,
    has_looked: Arc<AtomicBool>,
    /// Not before the first check, and not after a failure.
    swarm: Option<Swarm>,
    /// The pieces that the chosen files need, and how many bytes they have.
    wanted: Bitfield,
    bytes_wanted: u64,
    /// Bytes of all good pieces, and of the wanted ones among them.
    bytes_have: u64,
    bytes_wanted_have: u64,
    was_complete: bool,

    peers_made: u64,
    /// The tasks that read from peers and write to them.
    wires: JoinSet<()>,
    events: mpsc::Receiver<(PeerKey, FromPeer)>,
    to_events: mpsc::Sender<(PeerKey, FromPeer)>,
    addresses: Addresses,
    dials: JoinSet<Dialled>,
    is_dial_due: bool,
    next_eviction: Duration,
    last_second: Duration,

    trackers: TrackerList,
    /// The task that talks to them, if there are any.
    tracker_task: JoinSet<()>,
    wish: watch::Sender<Wish>,
    reports: mpsc::Receiver<Report>,

    /// Since the torrent was added, and before that. The earlier ones are
    /// from the resume state and can be any number.
    counters: Counters,
    earlier: Counters,
    seeding: Duration,
    last_tick: Duration,
}

impl Torrent {
    /// Sets everything up. The checks of what the caller gave are done.
    pub(super) fn new(
        request: TorrentRequest,
        shared: Shared,
        place: Place,
        channels: Channels,
        announcer: Option<Announcer>,
    ) -> Self {
        let info = request.metainfo.info().clone();
        let files = match request.files.is_empty() {
            true => vec![Priority::Normal; info.files().len()],
            false => request.files,
        };
        let saved = Saved::from_bytes(&request.resume, info.info_hash()).unwrap_or_default();
        let (to_events, events) = mpsc::channel(EVENTS);
        let (wish, wishes) = watch::channel(Wish::default());
        let (to_reports, reports) = mpsc::channel(4);
        let mut list = TrackerList::default();
        let mut tracker_task = JoinSet::new();
        if let Some(announcer) = announcer {
            list = TrackerList::new(announcer.tiers());
            let goodbye = shared.timing.goodbye;
            tracker_task.spawn(trackers::run(announcer, wishes, to_reports, goodbye));
        }
        // The storage and the picker have been able to count them.
        let pieces = info.piece_count() as u32;
        let mut addresses = Addresses::new(shared.timing.redial);
        for peer in request.peers {
            addresses.add(peer, PeerSource::Caller);
        }
        Self {
            disk: Disk::new(request.storage, shared.disk.clone()),
            place,
            channels,
            phase: Phase::Paused,
            started: Instant::now(),
            files,
            choices: VecDeque::new(),
            is_sequential: request.sequential,
            down: request.down,
            up: request.up,
            seed_limit: request.seeding,
            upload_slots: request.upload_slots,
            checks: 0,
            saved: saved.storage,
            has_looked: Arc::default(),
            swarm: None,
            wanted: Bitfield::none(pieces),
            bytes_wanted: 0,
            bytes_have: 0,
            bytes_wanted_have: 0,
            was_complete: false,
            peers_made: 0,
            wires: JoinSet::new(),
            events,
            to_events,
            addresses,
            dials: JoinSet::new(),
            is_dial_due: false,
            next_eviction: Duration::ZERO,
            last_second: Duration::ZERO,
            trackers: list,
            tracker_task,
            wish,
            reports,
            counters: Counters::default(),
            earlier: Counters {
                uploaded: saved.uploaded,
                downloaded: saved.downloaded,
                wasted: 0,
            },
            seeding: saved.seeding,
            last_tick: Duration::ZERO,
            info,
            shared,
        }
    }

    /// Runs the torrent until it is stopped or has given enough.
    pub(super) async fn run(mut self, is_paused: bool) {
        if !is_paused {
            self.start();
        }
        self.publish();
        let mut ticks = interval(TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let most_waiting = self.shared.disk_queue.saturating_mul(2);
        let answer = loop {
            let mut is_over = false;
            tokio::select! {
                command = self.channels.commands.recv() => match command {
                    Some(Command::Stop(answer)) => break Some(answer),
                    Some(command) => self.command(command),
                    // The session has no torrents any more.
                    None => break None,
                },
                done = self.disk.next() => self.done(done),
                // Peers have to wait as long as the disk is far behind.
                Some(event) = self.events.recv(), if self.disk.waiting() < most_waiting => {
                    self.event(event);
                    // Those that are there as well, so that what they lead to
                    // is worked out once.
                    for _ in 1..EVENTS {
                        match self.events.try_recv() {
                            Ok(event) => self.event(event),
                            Err(_) => break,
                        }
                    }
                }
                Some(arrival) = self.channels.arrivals.recv() => self.arrived(arrival),
                Some(dialled) = self.dials.join_next() => {
                    if let Ok((address, permit, result)) = dialled {
                        self.dialled(address, permit, result);
                    }
                }
                Some(report) = self.reports.recv() => self.reported(report),
                _ = ticks.tick() => is_over = self.tick(),
            }
            self.settle();
            if is_over {
                break None;
            }
        };
        self.finish(answer).await;
    }

    /// The time since the torrent was added.
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn piece_size(&self, piece: u32) -> u64 {
        self.info.piece_size(piece as usize).unwrap_or(0)
    }

    // From one phase to the next.

    /// Goes on from wherever it is.
    fn start(&mut self) {
        match self.phase {
            Phase::Checking(_) | Phase::Active => return,
            Phase::Paused | Phase::Failed(_) => {}
        }
        if self.swarm.is_some() {
            self.activate();
        } else {
            self.check();
        }
    }

    /// Finds out what is on the disk, after everything that is still to be
    /// written.
    fn check(&mut self) {
        self.checks += 1;
        let number = self.checks;
        let total = self.wanted.pieces();
        let progress = Arc::new([AtomicU32::new(0), AtomicU32::new(total)]);
        let cancel = Arc::new(AtomicBool::new(false));
        let selection = selection(&self.files);
        let (note, is_cancelled) = (progress.clone(), cancel.clone());
        let (saved, has_looked) = (self.saved.clone(), self.has_looked.clone());
        let interest = self.disk.check(move |storage| {
            if is_cancelled.load(Ordering::Relaxed) {
                return Special::Nothing;
            }
            let found = || {
                storage.get().set_selection(selection)?;
                // A later check goes on where an earlier one was broken off.
                let saved = match has_looked.load(Ordering::Relaxed) {
                    true => storage.save()?,
                    false => saved,
                };
                let mut note = |at: storage::CheckProgress| {
                    note[0].store(at.done, Ordering::Relaxed);
                    note[1].store(at.total, Ordering::Relaxed);
                };
                let have = storage.resume(&saved, &mut note, &is_cancelled);
                if matches!(have, Ok(_) | Err(storage::Error::Cancelled)) {
                    has_looked.store(true, Ordering::Relaxed);
                }
                let have = have?;
                let wanted = storage.get().wanted();
                Ok(Found { have, wanted })
            };
            Special::Checked(number, found())
        });
        self.phase = Phase::Checking(Check {
            number,
            files: self.files.clone(),
            progress,
            cancel,
            _interest: interest,
        });
    }

    fn checked(&mut self, number: u64, result: Result<Found, storage::Error>) {
        let Phase::Checking(check) = &self.phase else {
            return;
        };
        if check.number != number {
            return;
        }
        if check.files != self.files {
            // Others were chosen meanwhile. What was found is known now.
            self.check();
            return;
        }
        let found = match result {
            Ok(found) => found,
            Err(error) => return self.fail(error.into()),
        };
        let rules = Rules {
            timing: self.shared.timing,
            upload_slots: self.upload_slots,
            port: self.shared.port,
        };
        let swarm = random_bytes().map_err(Error::from).and_then(|seed| {
            let seed = u64::from_be_bytes(seed);
            Swarm::new(self.info.clone(), &found.have, &self.files, rules, seed)
                .map_err(Error::from)
        });
        let mut swarm = match swarm {
            Ok(swarm) => swarm,
            Err(error) => return self.fail(error),
        };
        swarm.set_sequential(self.is_sequential);
        self.swarm = Some(swarm);
        self.count_bytes(found.wanted);
        self.was_complete = false;
        self.activate();
        self.note_complete();
    }

    /// Counts anew after the check, or when other files are wanted.
    fn count_bytes(&mut self, wanted: Bitfield) {
        let Some(swarm) = &self.swarm else {
            return;
        };
        self.wanted = wanted;
        (self.bytes_wanted, self.bytes_have, self.bytes_wanted_have) = (0, 0, 0);
        for piece in 0..self.wanted.pieces() {
            let size = self.piece_size(piece);
            let (is_wanted, is_there) = (self.wanted.get(piece), swarm.pieces().get(piece));
            self.bytes_wanted += if is_wanted { size } else { 0 };
            self.bytes_have += if is_there { size } else { 0 };
            self.bytes_wanted_have += if is_wanted && is_there { size } else { 0 };
        }
    }

    /// Lets peers in and looks for others.
    fn activate(&mut self) {
        self.phase = Phase::Active;
        self.place.open(true);
        self.is_dial_due = true;
    }

    /// Closes all connections and lets nobody in.
    fn leave(&mut self) {
        self.place.open(false);
        // With the attempts go the connections that have come about and that
        // nobody has looked at yet.
        self.dials = JoinSet::new();
        self.addresses.release_dialled(self.now());
        while let Ok(arrival) = self.channels.arrivals.try_recv() {
            drop(arrival);
        }
        if let Some(swarm) = &mut self.swarm {
            swarm.close_all(Why::Leaving);
        }
        self.settle();
    }

    fn pause(&mut self) {
        if matches!(self.phase, Phase::Checking(_) | Phase::Active) {
            // This breaks off a check.
            self.phase = Phase::Paused;
            self.leave();
        }
    }

    /// Gives up until somebody says that it should go on.
    fn fail(&mut self, error: Error) {
        if let Phase::Failed(_) = self.phase {
            return;
        }
        debug!(info_hash = %self.info.info_hash(), %error, "a torrent has failed");
        self.phase = Phase::Failed(error.clone());
        self.leave();
        self.disk.clear();
        // What of it is good is found out by the next check.
        self.swarm = None;
        for choice in self.choices.drain(..) {
            self.files = choice.files;
            let _ = choice.answer.send(Err(error.clone()));
        }
    }

    /// To be called whenever pieces have come or other files are wanted.
    fn note_complete(&mut self) {
        let is_complete = self.swarm.as_ref().is_some_and(Swarm::is_complete);
        if is_complete && !self.was_complete {
            self.disk.apart(|storage| Special::Synced(storage.sync()));
        }
        self.was_complete = is_complete;
    }

    // What the caller wants.

    fn command(&mut self, command: Command) {
        match command {
            Command::Pause(answer) => {
                self.pause();
                self.publish();
                let _ = answer.send(());
            }
            Command::Resume(answer) => {
                self.start();
                self.publish();
                let _ = answer.send(());
            }
            Command::SetFiles(files, answer) => self.choose(Choice { files, answer }),
            Command::SetSequential(is_sequential) => {
                self.is_sequential = is_sequential;
                if let Some(swarm) = &mut self.swarm {
                    swarm.set_sequential(is_sequential);
                }
            }
            Command::SetSeeding(limit) => self.seed_limit = limit,
            Command::AddPeers(source, peers) => self.add_peers(source, peers),
            Command::ResumeState(answer) => self.save(answer),
            Command::Peers(answer) => {
                let now = self.now();
                let peers = self.swarm.as_ref().map(|swarm| swarm.infos(now));
                let _ = answer.send(peers.unwrap_or_default());
            }
            Command::Trackers(answer) => {
                let _ = answer.send(self.trackers.list());
            }
            Command::Pieces(answer) => {
                let _ = answer.send(self.swarm.as_ref().map(|swarm| swarm.pieces().clone()));
            }
            // The loop has taken it.
            Command::Stop(_) => {}
        }
    }

    /// Has the state put together that is to be kept.
    fn save(&mut self, answer: oneshot::Sender<Result<Vec<u8>, Error>>) {
        let info_hash = self.info.info_hash();
        let state = Saved {
            uploaded: self.earlier.uploaded.saturating_add(self.counters.uploaded),
            downloaded: self
                .earlier
                .downloaded
                .saturating_add(self.counters.downloaded),
            seeding: self.seeding,
            storage: self.saved.clone(),
        };
        if !self.has_looked.load(Ordering::Relaxed) {
            // Nobody has looked at the files.
            let _ = answer.send(Ok(state.to_bytes(info_hash)));
            return;
        }
        self.disk.apart(move |storage| {
            let saved = storage.save().map(|storage| {
                let state = Saved { storage, ..state };
                state.to_bytes(info_hash)
            });
            let _ = answer.send(saved.map_err(Error::from));
            Special::Nothing
        });
    }

    /// Other files are wanted.
    ///
    /// The picker must never ask for a piece that the storage would not take.
    /// So first the picker forgets what is not wanted any more, then the
    /// storage changes, after the blocks that have come before, and then the
    /// picker learns what is new.
    fn choose(&mut self, choice: Choice) {
        if choice.files.len() != self.files.len() {
            let error = crate::picker::PickerError::FileCount {
                expected: self.files.len(),
                actual: choice.files.len(),
            };
            let _ = choice.answer.send(Err(error.into()));
            return;
        }
        if self.swarm.is_none() {
            // The next check begins with them.
            self.files = choice.files;
            let _ = choice.answer.send(Ok(()));
            return;
        }
        let selection = selection(&choice.files);
        self.choices.push_back(choice);
        self.apply_files();
        self.disk.alone(move |storage| {
            let storage = storage.get();
            let selected = storage.set_selection(selection);
            Special::Selected(selected.map(|()| storage.wanted()))
        });
    }

    /// The storage has taken over the first choice that waits, or not.
    fn chosen(&mut self, result: Result<Bitfield, storage::Error>) {
        // After a failure there is none.
        let Some(choice) = self.choices.pop_front() else {
            return;
        };
        match result {
            Ok(wanted) => {
                self.files = choice.files;
                self.apply_files();
                self.count_bytes(wanted);
                self.note_complete();
                self.publish();
                let _ = choice.answer.send(Ok(()));
            }
            Err(error) => {
                self.apply_files();
                let _ = choice.answer.send(Err(error.into()));
            }
        }
    }

    /// Tells the picker what is wanted by the files that hold now and by all
    /// choices that wait.
    fn apply_files(&mut self) {
        let mut files = self.files.clone();
        for choice in &self.choices {
            for (file, chosen) in files.iter_mut().zip(&choice.files) {
                *file = (*file).min(*chosen);
            }
        }
        let now = self.now();
        let is_changing = !self.choices.is_empty();
        if let Some(swarm) = &mut self.swarm
            && let Err(error) = swarm.set_files(&files, is_changing, now)
        {
            // Their number was checked.
            self.fail(error.into());
        }
    }

    // Peers come.

    /// The only way in for addresses.
    fn add_peers(&mut self, source: PeerSource, peers: impl IntoIterator<Item = SocketAddr>) {
        if self.info.is_private() && !source.is_for_private() {
            return;
        }
        for peer in peers {
            if let Some(peer) = usable(peer)
                && !self.shared.bans.is_banned(peer)
            {
                self.is_dial_due |= self.addresses.add(peer, source);
            }
        }
    }

    fn dial(&mut self) {
        let now = self.now();
        let (Phase::Active, Some(swarm)) = (&self.phase, &mut self.swarm) else {
            return;
        };
        let max = self.shared.max_peers;
        let per_ip = self.shared.max_peers_per_ip;
        // Those that are under way count as well, or each call would add as
        // many again.
        let mut dials = self.addresses.dials_per_ip();
        let is_full = swarm.count() + self.dials.len() >= max
            || self.shared.connections.available_permits() == 0;
        // A seed that nobody uses has to make room for the other torrents.
        let is_needed = match swarm.is_complete() {
            true => self.shared.connections.available_permits() == 0,
            false => {
                is_full
                    && self.addresses.has_ready(now, |address, id, is_seed| {
                        let others = dials.get(&address.ip()).copied().unwrap_or(0);
                        swarm.may_dial(address, id, is_seed, others, per_ip)
                    })
            }
        };
        if is_needed && now >= self.next_eviction {
            self.next_eviction = now + EVICT_EVERY;
            swarm.evict(None, now);
        }
        let room = max.saturating_sub(swarm.count() + self.dials.len());
        let room = room
            .min(MOST_DIALS.saturating_sub(self.dials.len()))
            .min(self.shared.connections.available_permits());
        let next = self.addresses.next(room, now, |address, id, is_seed| {
            // Another torrent may have found out about it meanwhile.
            if self.shared.bans.is_banned(address) {
                return false;
            }
            let others = dials.entry(address.ip()).or_default();
            let may = swarm.may_dial(address, id, is_seed, *others, per_ip);
            *others += usize::from(may);
            may
        });
        for address in next {
            let Ok(permit) = self.shared.connections.clone().try_acquire_owned() else {
                self.addresses.released(address, now);
                continue;
            };
            let limit = self.shared.timing.connect;
            let ours = Handshake {
                reserved: OFFERED,
                info_hash: self.info.info_hash(),
                peer_id: self.shared.peer_id,
            };
            self.dials.spawn(async move {
                let result = wire::dial(address, ours, limit).await;
                (address, permit, result)
            });
        }
    }

    fn dialled(
        &mut self,
        address: SocketAddr,
        permit: OwnedSemaphorePermit,
        result: Result<(TcpStream, Handshake), NoPeer>,
    ) {
        let now = self.now();
        self.is_dial_due = true;
        let (socket, handshake) = match result {
            _ if !matches!(self.phase, Phase::Active) => {
                self.addresses.released(address, now);
                return;
            }
            Ok(connected) => connected,
            Err(error) => {
                debug!(%address, %error, "no peer there");
                self.addresses.ended(address, now, false);
                return;
            }
        };
        let id = handshake.peer_id;
        let source = self.addresses.source(address);
        self.addresses.connected(address, id);
        if id == self.shared.peer_id || self.shared.bans.is_known(address.ip(), id) {
            // That was us, or somebody who has connected to us before and
            // broke the rules.
            self.addresses.ban(address);
            return;
        }
        // Others can have connected to us in the meantime. An attempt keeps
        // none of them out, because most lead nowhere. If it is to the same
        // peer as another connection, one of the two goes anyway.
        let is_full = self.swarm.as_mut().is_some_and(|swarm| {
            swarm.count() >= self.shared.max_peers
                && !swarm.is_connected_to(id)
                && !swarm.evict(None, now)
        });
        if is_full {
            self.addresses.released(address, now);
            return;
        }
        let arrival = Arrival {
            socket,
            address,
            handshake,
            permit,
        };
        let source = source.unwrap_or(PeerSource::Caller);
        if !self.admit(arrival, source, false) {
            self.addresses.ended(address, now, false);
        }
    }

    /// Somebody has connected to us.
    fn arrived(&mut self, arrival: Arrival) {
        let now = self.now();
        let ip = arrival.address.ip();
        let bans = &self.shared.bans;
        if bans.is_out(ip) || bans.is_known(ip, arrival.handshake.peer_id) {
            return;
        }
        let (Phase::Active, Some(swarm)) = (&self.phase, &mut self.swarm) else {
            return;
        };
        if swarm.count_from(ip, true) >= self.shared.max_peers_per_ip && !swarm.evict(Some(ip), now)
        {
            return;
        }
        let max = self.shared.max_peers;
        let is_full = swarm.count() >= max
            || !swarm.is_complete() && swarm.incoming() >= max - max / KEPT_FREE;
        if is_full && !swarm.evict(None, now) {
            return;
        }
        self.admit(arrival, PeerSource::Incoming, true);
    }

    /// Starts to talk to somebody who shook hands with us. False if there is
    /// a connection to that peer already.
    fn admit(&mut self, arrival: Arrival, source: PeerSource, is_incoming: bool) -> bool {
        let now = self.now();
        let us = self.shared.peer_id;
        let Some(swarm) = &mut self.swarm else {
            return false;
        };
        let Arrival {
            socket,
            address,
            handshake,
            permit,
        } = arrival;
        if !swarm.settle_double(us, handshake.peer_id, address, is_incoming, now) {
            return false;
        }
        self.peers_made += 1;
        let key = PeerKey(self.peers_made);
        let (from, to) = socket.into_split();
        let (packets, to_send) = mpsc::channel(PACKETS);
        let held = Arc::new(AtomicBool::new(false));
        let patience = self.shared.timing.idle;
        let (reader, writer) = (self.to_events.clone(), self.to_events.clone());
        let read = wire::read(key, from, reader, self.down.clone(), held.clone());
        let write = wire::write(key, to, to_send, writer, self.up.clone(), patience);
        let link = Link {
            packets,
            tasks: [self.wires.spawn(read), self.wires.spawn(write)],
            held,
            _permit: permit,
        };
        let newcomer = Newcomer {
            address,
            source,
            is_incoming,
            handshake,
            link,
        };
        swarm.join(key, newcomer, now);
        true
    }

    // News.

    fn event(&mut self, (key, event): (PeerKey, FromPeer)) {
        let now = self.now();
        let Some(swarm) = &mut self.swarm else {
            return;
        };
        match event {
            FromPeer::Bytes(bytes) => swarm.bytes(key, &bytes, now),
            FromPeer::Sent(bytes) => swarm.sent(key, bytes, now),
            FromPeer::Ended(error) => {
                debug!(%error, "a connection has ended");
                swarm.close(key, Why::Ended);
            }
        }
    }

    fn done(&mut self, done: Done<Special>) {
        let now = self.now();
        match done {
            Done::Written { piece, result } => {
                let Some(swarm) = &mut self.swarm else {
                    return;
                };
                match result {
                    Ok(Some(true)) => {
                        swarm.verified(piece, now);
                        let size = self.piece_size(piece);
                        self.bytes_have += size;
                        if self.wanted.get(piece) {
                            self.bytes_wanted_have += size;
                        }
                        self.note_complete();
                    }
                    Ok(Some(false)) => swarm.failed(piece),
                    Ok(None) => {}
                    Err(error) => self.fail(error.into()),
                }
            }
            Done::Read { peer, result } => {
                // After a failure this is old news.
                let Some(swarm) = &mut self.swarm else {
                    return;
                };
                match result {
                    Ok(blocks) => swarm.filled(peer, blocks),
                    Err(error) => self.fail(error.into()),
                }
            }
            Done::Other(Special::Checked(number, result)) => self.checked(number, result),
            Done::Other(Special::Selected(result)) => self.chosen(result),
            Done::Other(Special::Synced(Err(error))) => self.fail(error.into()),
            Done::Other(Special::Synced(Ok(())) | Special::Nothing) => {}
            Done::Crashed => self.fail(Error::Crashed),
        }
    }

    fn reported(&mut self, report: Report) {
        self.trackers.note(&report);
        if let Ok(announced) = report.result {
            let peers = announced.reply.peers.iter().map(|peer| peer.address);
            self.add_peers(PeerSource::Tracker, peers);
        }
    }

    // Time passes.

    /// True if the torrent has given enough.
    fn tick(&mut self) -> bool {
        let now = self.now();
        let passed = now - self.last_tick;
        self.last_tick = now;
        // Those that have ended are still in there.
        while self.wires.try_join_next().is_some() {}
        self.is_dial_due = true;

        let mut is_over = false;
        if let (Phase::Active, Some(swarm)) = (&self.phase, &mut self.swarm) {
            if now - self.last_second >= Duration::from_secs(1) {
                self.last_second = now;
                swarm.tick(now);
            }
            if swarm.is_complete() {
                self.seeding = self.seeding.saturating_add(passed);
                let sent = self.earlier.uploaded.saturating_add(self.counters.uploaded);
                is_over = self
                    .seed_limit
                    .is_reached(sent, self.bytes_have, self.seeding);
            }
        }
        self.publish();
        is_over
    }

    /// Does what the last news have led to.
    fn settle(&mut self) {
        let now = self.now();
        let was_complete = self.channels.stats.borrow().is_complete;
        if let Some(swarm) = &mut self.swarm {
            swarm.set_disk_busy(self.disk.waiting() >= self.shared.disk_queue);
            swarm.settle(now);
            let output = std::mem::take(&mut swarm.output);
            let counters = swarm.take_counters();
            self.counters.uploaded += counters.uploaded;
            self.counters.downloaded += counters.downloaded;
            self.counters.wasted += counters.wasted;
            for (block, data, is_last) in output.writes {
                self.disk.write(block, data, is_last);
            }
            for (peer, blocks) in output.reads {
                self.disk.read(peer, blocks);
            }
            for (key, address, id) in output.listening {
                if self.shared.bans.is_banned(address) {
                    // A bad one is back, with another name.
                    if let Some(swarm) = &mut self.swarm {
                        swarm.close(key, Why::Banned);
                    }
                    continue;
                }
                // Only if nobody else has named it: a peer can claim to be at
                // any port, and must not be able to speak for another one.
                // If somebody names it later, the claim is forgotten. Until
                // then, what counts as connected here has to be what the
                // swarm names when the peer goes, or it would never be free
                // again.
                if self.addresses.add(address, PeerSource::Incoming)
                    && let Some(address) = usable(address)
                    && let Some(swarm) = &mut self.swarm
                    && swarm.set_dial(key, address)
                {
                    self.addresses.claimed(address, id);
                }
            }
            for gone in output.gone {
                self.gone(gone, now);
            }
        }
        if std::mem::take(&mut self.is_dial_due) {
            self.dial();
        }
        if self.is_complete() != was_complete {
            self.publish();
        }
    }

    fn gone(&mut self, gone: Gone, now: Duration) {
        self.is_dial_due = true;
        if gone.why.is_offence() {
            self.shared.bans.offence(gone.ip, gone.id);
            self.addresses.ban_peer(gone.ip, gone.id);
            if let Some(swarm) = &mut self.swarm {
                swarm.close_banned(&gone);
            }
        }
        let Some(address) = gone.dial else {
            return;
        };
        if gone.is_incoming && !self.addresses.is_claim(address) {
            // Somebody better has named the address since, or it was dialled.
            // What this peer did says nothing about it.
            return;
        }
        self.addresses.set_seed(address, gone.is_seed);
        if gone.why.is_offence() && !gone.is_incoming {
            self.shared.bans.ban(address);
        }
        match gone.why {
            Why::Broke | Why::BadPiece => self.addresses.ban(address),
            Why::Leaving => self.addresses.released(address, now),
            // It has all we have. When more is wanted it is welcome again.
            Why::Useless if gone.is_seed && self.is_complete() => {
                self.addresses.released(address, now);
            }
            _ => self.addresses.ended(address, now, gone.was_good),
        }
    }

    fn is_complete(&self) -> bool {
        self.swarm.as_ref().is_some_and(Swarm::is_complete)
    }

    /// True if there are few peers, and nobody that is worth dialling now.
    fn is_hungry(&self) -> bool {
        let Some(swarm) = &self.swarm else {
            return false;
        };
        let per_ip = self.shared.max_peers_per_ip;
        let dials = self.addresses.dials_per_ip();
        !swarm.is_complete()
            && swarm.count() + self.dials.len() < FEW_PEERS.min(self.shared.max_peers)
            && !self
                .addresses
                .has_ready(self.now(), |address, id, is_seed| {
                    let others = dials.get(&address.ip()).copied().unwrap_or(0);
                    swarm.may_dial(address, id, is_seed, others, per_ip)
                })
    }

    /// Lets the others know how it is going: those who hold a handle, and the
    /// task that talks to the trackers.
    fn publish(&self) {
        let state = match &self.phase {
            Phase::Checking(check) => TorrentState::Checking {
                done: check.progress[0].load(Ordering::Relaxed),
                total: check.progress[1].load(Ordering::Relaxed),
            },
            Phase::Active if self.is_complete() => TorrentState::Seeding,
            Phase::Active => TorrentState::Downloading,
            Phase::Paused => TorrentState::Paused,
            Phase::Failed(error) => TorrentState::Failed(error.clone()),
        };
        self.publish_as(state);

        let wish = Wish {
            active: matches!(self.phase, Phase::Active),
            hungry: self.is_hungry(),
            progress: Progress {
                uploaded: self.counters.uploaded,
                downloaded: self.counters.downloaded,
                left: self.info.total_length() - self.bytes_have,
            },
        };
        self.wish.send_if_modified(|old| {
            let is_news = old.is_news(&wish);
            *old = wish;
            is_news
        });
    }

    fn publish_as(&self, state: TorrentState) {
        let now = self.now();
        let mut stats = TorrentStats::new(state, self.wanted.pieces());
        if let Some(swarm) = &self.swarm {
            stats.is_complete = swarm.is_complete();
            stats.pieces_have = swarm.pieces().count();
            stats.bytes_wanted = self.bytes_wanted;
            stats.bytes_have = self.bytes_wanted_have;
            stats.peers = swarm.count();
            stats.seeds = swarm.seeds();
            (stats.down_speed, stats.up_speed) = swarm.speeds(now);
            stats.buffered = swarm.memory();
        }
        stats.buffered += self.disk.waiting();
        stats.downloaded = self.counters.downloaded;
        stats.uploaded = self.counters.uploaded;
        stats.total_downloaded = self
            .earlier
            .downloaded
            .saturating_add(self.counters.downloaded);
        stats.total_uploaded = self.earlier.uploaded.saturating_add(self.counters.uploaded);
        stats.wasted = self.counters.wasted;
        stats.addresses = self.addresses.count();
        stats.seeding = self.seeding;
        self.channels.stats.send_replace(stats);
    }

    // The end.

    /// Leaves nothing behind but what is on the disk and the state for the
    /// next run.
    async fn finish(mut self, answer: Option<oneshot::Sender<()>>) {
        self.pause();
        self.publish();
        self.wires.shutdown().await;
        // What has arrived is still written and checked. Nothing new comes.
        self.drain().await;
        self.disk.apart(|storage| {
            if let Err(error) = storage.sync() {
                // The state is still good unless the power fails.
                debug!(%error, "the files could not be flushed");
            }
            Special::Nothing
        });

        // The task ends when there is nobody left to make a wish. It has a
        // time limit for the trackers; the second is for itself.
        let mut trackers = std::mem::take(&mut self.tracker_task);
        let limit = self.shared.timing.goodbye + Duration::from_secs(1);
        (self.wish, _) = watch::channel(Wish::default());
        self.reports.close();
        let goodbye = async {
            let _ = timeout(limit, trackers.join_next()).await;
            trackers.shutdown().await;
        };
        tokio::join!(goodbye, self.drain());

        let (to_us, saved) = oneshot::channel();
        self.save(to_us);
        self.drain().await;
        // Without it, everything is checked the next time.
        if let Ok(Ok(state)) = saved.await {
            let _ = self.channels.last_state.set(state);
        }
        let stats = self.channels.stats.clone();
        // From here on the session has forgotten the torrent, and nobody uses
        // the storage.
        drop(self);
        stats.send_modify(|stats| {
            stats.state = TorrentState::Stopped;
            (stats.down_speed, stats.up_speed, stats.buffered) = (0, 0, 0);
        });
        if let Some(answer) = answer {
            let _ = answer.send(());
        }
    }

    async fn drain(&mut self) {
        while !self.disk.is_idle() {
            let done = self.disk.next().await;
            self.done(done);
            self.settle();
        }
    }
}

/// The files that are wanted at all.
fn selection(files: &[Priority]) -> Selection {
    let wanted = files.iter().enumerate();
    let wanted = wanted.filter(|(_, priority)| **priority != Priority::Skip);
    Selection::only(wanted.map(|(file, _)| file))
}
