//! The task that owns a torrent. All that is known about it is in here, and
//! everybody else sends it news.

use std::collections::VecDeque;
use std::future::pending;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, warn};

use super::config::{Enough, SeedLimit, ratio};
use super::crowd::{Crowd, Work};
use super::disk::{Disk, Done, Interest};
use super::handle::{Command, TorrentState, TorrentStats};
use super::saved::Saved;
use super::swarm::{Counters, Rules, Swarm};
use super::{Error, TorrentStorage};
use crate::peer::Bitfield;
use crate::peer_id::random_bytes;
use crate::picker::{PickerError, Priority};
use crate::storage::{self, Layout, Selection};
use crate::{Info, Metainfo};

/// How often the time is looked at.
pub(super) const TICK: Duration = Duration::from_millis(250);

/// Looks at whether a torrent can be downloaded as the caller wants it.
pub(super) fn check(
    metainfo: &Metainfo,
    storage: &TorrentStorage,
    files: &[Priority],
) -> Result<(), Error> {
    let info = metainfo.info();
    can_have_peers(metainfo)?;
    if !is_for(storage.get().layout(), info) {
        return Err(Error::OtherStorage);
    }
    pieces(info)?;
    let (expected, actual) = (info.files().len(), files.len());
    if actual != 0 && actual != expected {
        return Err(PickerError::FileCount { expected, actual }.into());
    }
    Ok(())
}

/// Nobody but a tracker may name the peers of a private torrent.
pub(super) fn can_have_peers(metainfo: &Metainfo) -> Result<(), Error> {
    if metainfo.info().is_private() && metainfo.tracker_tiers().is_empty() {
        return Err(Error::PrivateWithoutTracker);
    }
    Ok(())
}

/// The number of pieces, if peers can speak of so many.
pub(super) fn pieces(info: &Info) -> Result<u32, Error> {
    u32::try_from(info.piece_count()).map_err(|_| {
        let error = PickerError::TooLarge {
            pieces: info.piece_count(),
            piece_length: info.piece_length(),
        };
        error.into()
    })
}

/// True if a storage was made for this torrent, as far as can be seen.
fn is_for(layout: &Layout, info: &Info) -> bool {
    let files = info.files();
    layout.piece_count() as usize == info.piece_count()
        && layout.piece_size(0) == info.piece_size(0)
        && layout.file_count() == files.len()
        && files
            .iter()
            .enumerate()
            .all(|(at, file)| layout.file_length(at) == file.length())
}

/// The ends of the channels that belong to the owner.
pub(super) struct Channels {
    pub(super) commands: mpsc::Receiver<Command>,
    pub(super) stats: watch::Sender<TorrentStats>,
    pub(super) last_state: Arc<OnceLock<Vec<u8>>>,
    pub(super) metainfo: Arc<OnceLock<Metainfo>>,
    /// The files are deleted next: nothing more need be written to them.
    pub(super) discards: watch::Receiver<bool>,
}

/// What a torrent is made of.
pub(super) struct What {
    pub(super) info: Info,
    pub(super) storage: TorrentStorage,
    /// Empty for all of them.
    pub(super) files: Vec<Priority>,
    pub(super) resume: Vec<u8>,
    pub(super) options: Options,
}

/// How it is to be downloaded and given to others.
#[derive(Debug, Clone, Copy)]
pub(super) struct Options {
    pub(super) is_sequential: bool,
    pub(super) seed_limit: SeedLimit,
    pub(super) upload_slots: usize,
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

/// The state of one torrent.
pub(super) struct Torrent {
    info: Info,
    crowd: Crowd,
    channels: Channels,
    phase: Phase,

    files: Vec<Priority>,
    choices: VecDeque<Choice>,
    is_sequential: bool,
    seed_limit: SeedLimit,
    upload_slots: usize,

    disk: Disk<Special>,
    checks: u64,
    /// What an earlier run knew. It holds until the storage has heard of it,
    /// in the first check.
    saved: Vec<u8>,
    has_looked: Arc<AtomicBool>,
    /// The pieces that the chosen files need, and how many bytes they have.
    wanted: Bitfield,
    bytes_wanted: u64,
    /// Bytes of all good pieces, and of the wanted ones among them.
    bytes_have: u64,
    bytes_wanted_have: u64,
    was_complete: bool,

    /// What was sent and received before the torrent was added. It is from
    /// the resume state and can be any number.
    earlier: Counters,
    seeding: Duration,
    /// The limit that it has reached. It ends then, whatever is said later.
    enough: Option<Enough>,
    last_tick: Duration,
}

impl Torrent {
    /// Sets everything up. The checks of what the caller gave are done.
    pub(super) fn new(what: What, crowd: Crowd, channels: Channels) -> Self {
        let What {
            info,
            storage,
            files,
            resume,
            options,
        } = what;
        let files = match files.is_empty() {
            true => vec![Priority::Normal; info.files().len()],
            false => files,
        };
        // Of anything but a state of this torrent the storage makes nothing.
        let bare = || Saved {
            storage: resume.clone(),
            ..Saved::default()
        };
        let saved = Saved::from_bytes(&resume, info.info_hash()).unwrap_or_else(bare);
        // The storage and the picker have been able to count them.
        let pieces = info.piece_count() as u32;
        Self {
            disk: Disk::new(storage, crowd.shared().disk.clone()),
            channels,
            phase: Phase::Paused,
            files,
            choices: VecDeque::new(),
            is_sequential: options.is_sequential,
            seed_limit: options.seed_limit,
            upload_slots: options.upload_slots,
            checks: 0,
            saved: saved.storage,
            has_looked: Arc::default(),
            wanted: Bitfield::none(pieces),
            bytes_wanted: 0,
            bytes_have: 0,
            bytes_wanted_have: 0,
            was_complete: false,
            earlier: Counters {
                uploaded: saved.uploaded,
                downloaded: saved.downloaded,
                wasted: 0,
            },
            seeding: saved.seeding,
            enough: None,
            last_tick: crowd.now(),
            info,
            crowd,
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
        let most_waiting = self.crowd.shared().disk_queue.saturating_mul(2);
        let answer = loop {
            // Peers have to wait as long as the disk is far behind.
            let may_read = self.disk.waiting() < most_waiting;
            tokio::select! {
                command = self.channels.commands.recv() => match command {
                    Some(Command::Stop(answer)) => break Some(answer),
                    Some(command) => self.command(command),
                    // The session has no torrents any more.
                    None => break None,
                },
                done = self.disk.next() => self.done(done),
                news = self.crowd.next(may_read) => self.crowd.take(news),
                _ = ticks.tick() => self.tick(),
            }
            self.settle();
            if self.enough.is_some() {
                break None;
            }
        };
        self.finish(answer).await;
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
        if self.crowd.swarm.is_some() {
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
            timing: self.crowd.shared().timing,
            upload_slots: self.upload_slots,
            port: self.crowd.shared().port,
            node_port: self.crowd.node_port(),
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
        self.crowd.set_swarm(Some(swarm));
        self.count_bytes(found.wanted);
        self.was_complete = false;
        self.activate();
        self.note_complete();
    }

    /// Counts anew after the check, or when other files are wanted.
    fn count_bytes(&mut self, wanted: Bitfield) {
        let Some(swarm) = &self.crowd.swarm else {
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
        self.crowd.open();
    }

    /// Closes all connections and lets nobody in.
    fn leave(&mut self) {
        let work = self.crowd.close();
        self.carry_out(work);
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
        self.crowd.set_swarm(None);
        for choice in self.choices.drain(..) {
            self.files = choice.files;
            let _ = choice.answer.send(Err(error.clone()));
        }
    }

    /// To be called whenever pieces have come or other files are wanted.
    fn note_complete(&mut self) {
        let is_complete = self.crowd.swarm.as_ref().is_some_and(Swarm::is_complete);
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
                if let Some(swarm) = &mut self.crowd.swarm {
                    swarm.set_sequential(is_sequential);
                }
            }
            Command::SetSeeding(limit) => self.seed_limit = limit,
            Command::SetUploadSlots(slots) => {
                self.upload_slots = slots;
                if let Some(swarm) = &mut self.crowd.swarm {
                    swarm.set_upload_slots(slots);
                }
            }
            Command::AddPeers(source, peers) => self.crowd.add_peers(source, peers),
            Command::ResumeState(answer) => self.save(answer),
            Command::Peers(answer) => {
                let _ = answer.send(self.crowd.peers());
            }
            Command::Trackers(answer) => {
                let _ = answer.send(self.crowd.trackers());
            }
            #[cfg(feature = "webseed")]
            Command::WebSeeds(answer) => {
                let _ = answer.send(self.crowd.web_seeds());
            }
            Command::Pieces(answer) => {
                let _ = answer.send(self.pieces());
            }
            Command::Choose(_, _, answer) => {
                let _ = answer.send(Err(Error::AlreadyStarted));
            }
            // The loop has taken it.
            Command::Stop(_) => {}
        }
    }

    /// The pieces that are there, as far as anybody knows.
    fn pieces(&self) -> Option<Bitfield> {
        match &self.crowd.swarm {
            Some(swarm) => Some(swarm.pieces().clone()),
            // A check is under way, or was broken off. One that has not begun
            // or has found nothing so far has nothing to say.
            None => Some(self.disk.have()).filter(|have| have.count() > 0),
        }
    }

    /// Has the state put together that is to be kept.
    fn save(&mut self, answer: oneshot::Sender<Result<Vec<u8>, Error>>) {
        let info_hash = self.info.info_hash();
        let (uploaded, downloaded) = self.totals();
        let state = Saved {
            uploaded,
            downloaded,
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
            let error = PickerError::FileCount {
                expected: self.files.len(),
                actual: choice.files.len(),
            };
            let _ = choice.answer.send(Err(error.into()));
            return;
        }
        if self.crowd.swarm.is_none() {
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
        let now = self.crowd.now();
        let is_changing = !self.choices.is_empty();
        if let Some(swarm) = &mut self.crowd.swarm
            && let Err(error) = swarm.set_files(&files, is_changing, now)
        {
            // Their number was checked.
            self.fail(error.into());
        }
    }

    // News.

    fn done(&mut self, done: Done<Special>) {
        let now = self.crowd.now();
        match done {
            Done::Written { piece, result } => {
                let Some(swarm) = &mut self.crowd.swarm else {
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
                let Some(swarm) = &mut self.crowd.swarm else {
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

    // Time passes.

    fn tick(&mut self) {
        let now = self.crowd.now();
        let passed = now - self.last_tick;
        self.last_tick = now;
        self.crowd.tick();

        if matches!(self.phase, Phase::Active) && self.crowd.is_complete() {
            self.seeding = self.seeding.saturating_add(passed);
            let (sent, _) = self.totals();
            let ratio = ratio(sent, chosen_size(&self.info, &self.files));
            self.enough = self.seed_limit.reached(ratio, self.seeding);
        }
        self.publish();
    }

    /// Does what the last news have led to.
    fn settle(&mut self) {
        let was_complete = self.channels.stats.borrow().is_complete;
        let is_busy = self.disk.waiting() >= self.crowd.shared().disk_queue;
        let work = self.crowd.settle(is_busy);
        self.carry_out(work);
        if self.crowd.is_complete() != was_complete {
            self.publish();
        }
    }

    fn carry_out(&mut self, work: Work) {
        for (block, data, is_last) in work.writes {
            self.disk.write(block, data, is_last);
        }
        for (peer, blocks) in work.reads {
            self.disk.read(peer, blocks);
        }
    }

    /// Bytes sent and received, with earlier runs.
    fn totals(&self) -> (u64, u64) {
        let now = self.crowd.counters();
        (
            self.earlier.uploaded.saturating_add(now.uploaded),
            self.earlier.downloaded.saturating_add(now.downloaded),
        )
    }

    /// Lets the others know how it is going: those who hold a handle, and the
    /// task that talks to the trackers.
    fn publish(&self) {
        let state = match &self.phase {
            Phase::Checking(check) => TorrentState::Checking {
                done: check.progress[0].load(Ordering::Relaxed),
                total: check.progress[1].load(Ordering::Relaxed),
            },
            Phase::Active if self.crowd.is_complete() => TorrentState::Seeding,
            Phase::Active => TorrentState::Downloading,
            Phase::Paused => TorrentState::Paused,
            Phase::Failed(error) => TorrentState::Failed(error.clone()),
        };
        self.crowd.tell(self.info.total_length() - self.bytes_have);

        let mut stats = TorrentStats::new(state, self.wanted.pieces());
        stats.buffered = self.disk.waiting();
        self.crowd.fill(&mut stats);
        if let Some(swarm) = &self.crowd.swarm {
            stats.is_complete = swarm.is_complete();
            stats.pieces_have = swarm.pieces().count();
            stats.bytes_wanted = self.bytes_wanted;
            stats.bytes_have = self.bytes_wanted_have;
        }
        (stats.total_uploaded, stats.total_downloaded) = self.totals();
        stats.seeding = self.seeding;
        stats.enough = self.enough;
        self.channels.stats.send_replace(stats);
    }

    // The end.

    /// Leaves nothing behind but what is on the disk and the state for the
    /// next run.
    async fn finish(mut self, answer: Option<oneshot::Sender<()>>) {
        self.pause();
        self.publish();
        self.crowd.hang_up().await;
        // What has arrived is still written and checked. Nothing new comes.
        self.write_rest().await;
        // The last that anybody hears of the pieces.
        self.publish();
        if !*self.channels.discards.borrow() {
            self.disk.apart(|storage| {
                if let Err(error) = storage.sync() {
                    // The state is still good unless the power fails.
                    debug!(%error, "the files could not be flushed");
                }
                Special::Nothing
            });
        }

        let goodbye = self.crowd.say_goodbye();
        tokio::join!(goodbye, self.drain());

        let (to_us, saved) = oneshot::channel();
        self.save(to_us);
        self.drain().await;
        // Without it, everything is checked the next time.
        match saved.await.unwrap_or(Err(Error::Crashed)) {
            Ok(state) => {
                let _ = self.channels.last_state.set(state);
            }
            Err(error) => {
                let info_hash = self.info.info_hash();
                warn!(%info_hash, %error, "there is no state of a torrent for the next run");
            }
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

    /// Like [`drain`](Self::drain), until nobody wants the files any more.
    /// What has not been begun by then is dropped.
    async fn write_rest(&mut self) {
        while !self.disk.is_idle() {
            tokio::select! {
                biased;
                () = raised(&mut self.channels.discards) => {
                    self.disk.clear();
                    self.publish();
                    return self.drain().await;
                }
                done = self.disk.next() => {
                    self.done(done);
                    self.settle();
                }
            }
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

/// Waits for this to be true, for ever if nobody is left to say so.
async fn raised(flag: &mut watch::Receiver<bool>) {
    if flag.wait_for(|is_raised| *is_raised).await.is_err() {
        pending().await
    }
}

/// The bytes of the files that are wanted, without what only fills their
/// pieces up.
fn chosen_size(info: &Info, files: &[Priority]) -> u64 {
    let files = info.files().iter().zip(files);
    let chosen =
        files.filter(|(file, priority)| **priority != Priority::Skip && !file.is_padding());
    chosen.map(|(file, _)| file.length()).sum()
}

/// The files that are wanted at all.
fn selection(files: &[Priority]) -> Selection {
    let wanted = files.iter().enumerate();
    let wanted = wanted.filter(|(_, priority)| **priority != Priority::Skip);
    Selection::only(wanted.map(|(file, _)| file))
}
