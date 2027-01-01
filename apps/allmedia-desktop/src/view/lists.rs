//! The files, the peers and the trackers of the torrent that the details pane
//! is about, and what becomes of a tick among its files (§5.11).
//!
//! The core tells these only when it is asked. So it is asked while one of
//! the three tabs is open in a window that can be seen, and then once a
//! second: see [`Lists`].

use std::{sync::Arc, time::Duration};

use allmedia_core::{
    CoreError, DiskProblem, FilePriority, JobId, TorrentCondition, TorrentDetails,
    TorrentPeerSource, TorrentProblem, TorrentStage, TorrentTracker,
};
use gpui::{AnyWindowHandle, AsyncApp, Context, SharedString, Task};
use tokio::sync::oneshot;
use tracing::warn;

use super::{
    MainView, error_text,
    model::{Row, State},
};
use crate::{
    details::{Download, File, Peer, Tab, Told, Torrent, Tracker, TrackerStatus},
    torrents::{shown, title},
};

/// Between two questions, whatever they are about.
const PAUSE: Duration = Duration::from_secs(1);

/// The name of the DHT among the trackers of the core.
const DHT: &str = "DHT";

/// What the core says of the one torrent, and who asks for it.
#[derive(Default)]
pub(super) struct Lists {
    /// Asks on and on, for as long as it is here.
    asking: Option<(JobId, Task<()>)>,
    /// On the executor's clock.
    asked_at: Option<std::time::Instant>,
    told: Option<Known>,
    /// What the user has ticked and the lists do not say yet, the newest last.
    ticks: Vec<Tick>,
    next_tick: u64,
    #[cfg(test)]
    pub(super) asked: usize,
    #[cfg(test)]
    pub(super) sight: Sight,
}

/// The last answer, as the pane shows it.
struct Known {
    id: JobId,
    files: Arc<Vec<File>>,
    /// The numbers the core has for them.
    numbers: Vec<usize>,
    torrent: Torrent,
}

struct Tick {
    number: u64,
    id: JobId,
    /// Its place in the list.
    file: usize,
    on: bool,
    course: Course,
}

/// How far the core is with a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Course {
    Sent,
    Done,
    /// It was done when the question was asked that has no answer yet.
    Asked,
}

impl Lists {
    /// The window goes, and with it whoever asks.
    pub(super) fn leave(&mut self) {
        self.asking = None;
        self.told = None;
        self.ticks.retain(|tick| tick.course == Course::Sent);
    }

    /// Puts what is known of the row's torrent into `download`.
    pub(super) fn fill(&self, row: &Row, finds_peers: bool, download: &mut Download) {
        let Some(facts) = row.torrent() else {
            return;
        };
        let id = row.job.id;
        let told = self.told.as_ref().filter(|told| told.id == id);
        // While it waits for its files they are chosen in the sheet.
        let has_files = facts.files.is_some() && row.state() != State::ChooseFiles;
        let Some(told) = told.filter(|_| facts.files.is_some()) else {
            download.awaits_files = has_files;
            download.torrent = Some(Torrent {
                told: match facts.files {
                    Some(_) => Told::NotYet,
                    None => Told::NoDetails,
                },
                ..Torrent::default()
            });
            return;
        };
        if has_files {
            download.files = self.ticked(told);
        }
        let mut torrent = told.torrent.clone();
        // One that has no peers yet asks nobody, and will when it has.
        if !matches!(
            facts.stage,
            TorrentStage::Downloading | TorrentStage::Seeding
        ) {
            torrent.exchange = None;
            if finds_peers && !torrent.is_private && torrent.dht.is_none() {
                torrent.dht = Some(Tracker::default());
            }
        }
        download.torrent = Some(torrent);
    }

    /// The files as the user wants them.
    fn ticked(&self, told: &Known) -> Arc<Vec<File>> {
        let mut files = told.files.clone();
        for tick in self.ticks.iter().filter(|tick| tick.id == told.id) {
            if files.get(tick.file).is_some_and(|it| it.ticked != tick.on) {
                Arc::make_mut(&mut files)[tick.file].ticked = tick.on;
            }
        }
        files
    }
}

impl Known {
    fn of(id: JobId, details: &TorrentDetails) -> Self {
        let info = &details.info;
        let files = info.files.iter().zip(&details.files).map(|(entry, file)| {
            let path = entry.path.iter().map(|part| shown(part));
            File {
                name: path.collect::<Vec<_>>().join("/").into(),
                size: file.length,
                done: file.has,
                ticked: file.priority != FilePriority::Skip,
            }
        });
        let peers = details.peers.iter().map(|peer| Peer {
            address: peer.address.to_string().into(),
            client: peer.client.as_deref().map(title),
            progress: f32::from(peer.percent) / 100.,
            down: peer.down_speed,
            up: peer.up_speed,
        });
        let is_dht = |tracker: &&TorrentTracker| tracker.name == DHT;
        let trackers = details.trackers.iter();
        let named = details.peers.iter().filter(|peer| {
            // By another peer.
            peer.source == TorrentPeerSource::PeerExchange
        });
        Self {
            id,
            files: Arc::new(files.collect()),
            numbers: info.files.iter().map(|entry| entry.index).collect(),
            torrent: Torrent {
                told: Told::All,
                peers: peers.collect(),
                trackers: trackers
                    .clone()
                    .filter(|it| !is_dht(it))
                    .map(tracker)
                    .collect(),
                dht: trackers.clone().find(is_dht).map(tracker),
                exchange: (!info.is_private).then(|| named.count()),
                is_private: info.is_private,
            },
        }
    }
}

/// A tracker with its answer, which a stranger has written.
fn tracker(tracker: &TorrentTracker) -> Tracker {
    let (status, message, peers) = match &tracker.condition {
        TorrentCondition::Working { peers } => (Some(TrackerStatus::Working), None, Some(*peers)),
        TorrentCondition::NotAnswering(why) => (Some(TrackerStatus::NotAnswering), Some(why), None),
        TorrentCondition::Refused(why) => (Some(TrackerStatus::Refused), Some(why), None),
        _ => (None, None, None),
    };
    Tracker {
        address: title(&tracker.name),
        status,
        message: message.map(|why| title(why)),
        peers,
        next_check: tracker.next.map(|next| next.as_secs()),
    }
}

impl MainView {
    /// The torrent whose lists are in sight, as far as the view knows.
    fn lists_wanted(&self, cx: &Context<Self>) -> Option<(JobId, AnyWindowHandle)> {
        let window = self.window.filter(|_| self.pane.is_open())?;
        let tab = self.pane.view.read(cx).tab();
        let [id] = self.selected()[..] else {
            return None;
        };
        let facts = self.list.get(id)?.torrent()?;
        let has_lists = matches!(tab, Tab::Files | Tab::Peers | Tab::Trackers);
        (has_lists && facts.files.is_some()).then_some((id, window))
    }

    /// Asks for the lists from now on, or not any more.
    pub(super) fn follow_lists(&mut self, cx: &mut Context<Self>) {
        let wanted = self.lists_wanted(cx);
        let asked = self.pane.lists.asking.as_ref().map(|(id, _)| *id);
        if asked == wanted.map(|(id, _)| id) {
            return;
        }
        self.pane.lists.asking = wanted.map(|(id, window)| {
            let asking = cx.spawn(async move |this, cx| {
                // It ends with the view, and is dropped before that when
                // nobody needs the lists.
                while ask_once(id, window, &this, cx).await.is_some() {}
            });
            (id, asking)
        });
        // What is known of this one stays while another tab is open: it comes
        // back with that until there is an answer.
        if let (Some((id, _)), Some(told)) = (wanted, &self.pane.lists.told)
            && told.id != id
        {
            let lists = &mut self.pane.lists;
            lists.told = None;
            // The next answer about the other one has what was done to it.
            lists.ticks.retain(|tick| tick.course == Course::Sent);
        }
    }

    /// Whether the pane asks for everything about this torrent already.
    pub(super) fn has_lists_asked(&self, id: JobId) -> bool {
        let asking = self.pane.lists.asking.as_ref();
        asking.is_some_and(|(asked, _)| *asked == id)
    }

    fn take_lists(&mut self, id: JobId, details: TorrentDetails, cx: &mut Context<Self>) {
        let lists = &mut self.pane.lists;
        lists.told = Some(Known::of(id, &details));
        lists.ticks.retain(|tick| tick.course != Course::Asked);
        if self.list.take_pieces(id, details) {
            // The bar of its row has changed too.
            cx.notify();
        }
        self.refresh_details(cx);
    }

    // ---- ticks --------------------------------------------------------------

    /// The user wants the file at this place of the list, or does not. It is
    /// so on screen at once, and for good once the core has done it.
    pub(super) fn tick_file(&mut self, file: usize, on: bool, cx: &mut Context<Self>) {
        let lists = &mut self.pane.lists;
        let Some(told) = &lists.told else {
            return;
        };
        let (id, files) = (told.id, lists.ticked(told));
        let (Some(it), Some(&index)) = (files.get(file), told.numbers.get(file)) else {
            return;
        };
        if it.ticked == on {
            return;
        }
        if !on {
            if files.iter().filter(|file| file.ticked).count() == 1 {
                return self.warn(LAST_FILE, cx);
            }
            if it.done > 0 {
                let text = stays(&it.name);
                self.say(text, cx);
            }
        }
        let name = it.name.clone();
        let lists = &mut self.pane.lists;
        let number = lists.next_tick;
        lists.next_tick += 1;
        lists.ticks.push(Tick {
            number,
            id,
            file,
            on,
            course: Course::Sent,
        });
        self.refresh_details(cx);
        let core = self.core.clone();
        let wish = match on {
            true => FilePriority::Normal,
            false => FilePriority::Skip,
        };
        cx.spawn(async move |this, cx| {
            let made = core.set_files(id, vec![(index, wish)]).await;
            let _ = this.update(cx, |this, cx| this.ticked(number, &name, on, made, cx));
        })
        .detach();
    }

    /// The core has done what was ticked, or can't.
    fn ticked(
        &mut self,
        number: u64,
        name: &str,
        on: bool,
        made: Result<(), CoreError>,
        cx: &mut Context<Self>,
    ) {
        let Lists { ticks, told, .. } = &mut self.pane.lists;
        let Some(at) = ticks.iter().position(|tick| tick.number == number) else {
            return;
        };
        match made {
            // Nothing old is shown that it would have to correct.
            Ok(()) if told.as_ref().is_none_or(|told| told.id != ticks[at].id) => {
                ticks.remove(at);
            }
            Ok(()) => ticks[at].course = Course::Done,
            Err(e) => {
                ticks.remove(at);
                warn!("the files of a torrent stay as they were: {e}");
                self.complain(not_ticked(&e, name, on), cx);
                self.refresh_details(cx);
            }
        }
    }
}

/// Waits for its time and for somebody to look, asks the core once, and hands
/// the answer over. `None` when there is nobody left to hand it to.
async fn ask_once(
    id: JobId,
    window: AnyWindowHandle,
    view: &gpui::WeakEntity<MainView>,
    cx: &mut AsyncApp,
) -> Option<()> {
    let asked_at = view.update(cx, |this, _| this.pane.lists.asked_at).ok()?;
    let now = cx.background_executor().now();
    let since = asked_at.map(|at| now.saturating_duration_since(at));
    if let Some(left) = since.and_then(|since| PAUSE.checked_sub(since)) {
        cx.background_executor().timer(left).await;
    }
    in_sight(window, view, cx).await?;
    let core = view
        .update(cx, |this, cx| {
            let lists = &mut this.pane.lists;
            lists.asked_at = Some(cx.background_executor().now());
            #[cfg(test)]
            {
                lists.asked += 1;
            }
            for tick in &mut lists.ticks {
                if tick.course == Course::Done && tick.id == id {
                    tick.course = Course::Asked;
                }
            }
            this.core.clone()
        })
        .ok()?;
    match core.torrent(id).await {
        Ok(details) => view
            .update(cx, |this, cx| this.take_lists(id, details, cx))
            .ok(),
        // It is being removed, or the app is on its way out: what was there
        // stays until the row goes.
        Err(_) => Some(()),
    }
}

/// Waits until the window is drawn the next time. The system asks for no
/// frame of a window that nobody can see: one that is behind another, in the
/// Dock, or hidden with the app. `None` when the window is gone.
pub(super) async fn in_sight(
    window: AnyWindowHandle,
    view: &gpui::WeakEntity<MainView>,
    cx: &mut AsyncApp,
) -> Option<()> {
    let (drawn, next) = oneshot::channel();
    #[cfg(test)]
    {
        // A window of the tests gets no frame either.
        let _ = window;
        view.update(cx, |this, _| this.pane.lists.sight.wait(drawn))
            .ok()?;
    }
    #[cfg(not(test))]
    {
        let _ = view;
        window
            .update(cx, |_, window, _| {
                window.on_next_frame(move |_, _| {
                    let _ = drawn.send(());
                });
            })
            .ok()?;
    }
    next.await.ok()
}

/// Stands in for the system, which knows whether a window can be seen.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Sight {
    is_hidden: bool,
    waiting: Vec<oneshot::Sender<()>>,
}

#[cfg(test)]
impl Sight {
    fn wait(&mut self, drawn: oneshot::Sender<()>) {
        self.waiting.push(drawn);
        self.look();
    }

    pub(super) fn hide(&mut self, is_hidden: bool) {
        self.is_hidden = is_hidden;
        self.look();
    }

    fn look(&mut self) {
        if !self.is_hidden {
            for drawn in self.waiting.drain(..) {
                let _ = drawn.send(());
            }
        }
    }
}

// ---- words ------------------------------------------------------------------

const LAST_FILE: &str =
    "One file has to stay ticked. To download none of them, pause or remove the torrent.";

/// What is on disk of a file that is left out from now on.
fn stays(name: &str) -> SharedString {
    format!("What there is of “{name}” stays on disk. Tick it again to go on from there.").into()
}

/// Why a tick was taken back.
fn not_ticked(error: &CoreError, name: &str, on: bool) -> String {
    let left = match on {
        true => "stays left out",
        false => "stays ticked",
    };
    match error {
        CoreError::InvalidItems(_) => LAST_FILE.to_owned(),
        CoreError::NotAllowed(_) => {
            "The files of this torrent can’t be changed at the moment.".to_owned()
        }
        CoreError::Failed(why) if why.facts.torrent == Some(TorrentProblem::DataDamaged) => {
            format!(
                "“{name}” {left}. Files of this torrent have changed on disk, and nothing is written \
             over them."
            )
        }
        CoreError::Failed(why) if why.facts.disk == Some(DiskProblem::Other) => format!(
            "“{name}” {left}. Something else is in its place: move that away, then tick it again."
        ),
        error => error_text(error),
    }
}
