//! What the window shows, as plain data: no gpui types, so it can be tested
//! without a window.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_core::{
    CoreEvent, DiskProblem, FailureFacts, FailureKind, JobId, JobProgress, JobRange, JobState,
    JobView, Settings, TorrentFacts, TorrentStage, TorrentTrouble,
};

use super::{
    failures::{self, Said},
    history::{History, now},
    needs::{self, Surroundings},
    pieces::Pieces,
    words,
};
use crate::{
    format::{self, Day},
    paths,
    sheet::{media_length, one_line},
    theme::{
        COL_ACTIONS_W, COL_PROGRESS_NARROW_W, COL_PROGRESS_W, COL_RATE_W, FileKind,
        ROW_BREAK_ACTIONS, ROW_BREAK_PROGRESS, SP_16,
    },
    torrents, tray,
};

#[cfg(test)]
mod tests;

/// One line in the list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub(super) job: JobView,
    pub(super) speed: u64,
    pub(super) eta: Option<u64>,
    pub(super) connections: u16,
    /// The core waits for an answer about what is behind the link, and the
    /// window has not seen yet whether that is the user's to give. Nobody is
    /// asked about a file: it is taken as it is. Until it is known, the media
    /// is still being found. So it is once somebody has answered, until the
    /// core says how it goes on.
    unopened: bool,
    /// What the page has, if the window has looked: its title does not say.
    media: Option<FileKind>,
    /// Which pieces of a torrent are on disk.
    pub(super) pieces: Pieces,
    /// The download completed while the window was watching it: its bar
    /// shows the completion step until the view ends it.
    pub(super) completing: bool,
    /// When the state last changed, if the window saw that.
    pub(super) changed: Option<Instant>,
    /// When a button that can take the row away last came to its place, in
    /// the row or with it, if the window saw that. Until a hand can have
    /// seen it too, a press there was meant for what stood there before.
    pub(super) remove_moved: Option<Instant>,
    /// Its speed so far, and what happened to it.
    pub(super) history: History,
}

/// What the tray is told of a download.
impl tray::Download for Row {
    fn job(&self) -> &JobView {
        &self.job
    }

    fn speed(&self) -> u64 {
        self.speed
    }

    fn name(&self) -> Cow<'_, str> {
        self.name()
    }
}

impl Row {
    pub(super) fn new(job: JobView) -> Self {
        Self {
            job,
            speed: 0,
            eta: None,
            connections: 0,
            unopened: false,
            media: None,
            pieces: Pieces::default(),
            completing: false,
            changed: None,
            remove_moved: None,
            history: History::default(),
        }
    }

    /// One the window hears of while it is there to look into it.
    fn told(job: JobView) -> Self {
        let mut row = Self {
            unopened: State::of(&job).is_choice(),
            ..Self::new(job)
        };
        row.log_added();
        row
    }

    /// Takes what the core says of this download now.
    fn set_job(&mut self, mut job: JobView) {
        let waits = State::of(&job).is_choice();
        if waits && self.is_stuck() {
            // To the core nothing has happened.
            job.state = self.job.state.clone();
            job.details.failure = self.job.details.failure;
            job.details.facts = self.job.details.facts.clone();
        }
        let waited = State::of(&self.job).is_choice();
        self.change(|row| {
            row.unopened = waits && (row.unopened || !waited);
            row.job = job;
        });
    }

    /// Changes the row, and notes the time of what a user sees change.
    fn change(&mut self, change: impl FnOnce(&mut Self)) {
        let (state, was_last) = (self.state(), self.is_more_last());
        let was_cancel = self.has_cancel();
        change(self);
        let now = Instant::now();
        if self.state() != state {
            self.pieces.grow_old();
            self.changed = Some(now);
            self.log_state();
        }
        if self.is_more_last() != was_last || self.has_cancel() != was_cancel {
            self.remove_moved = Some(now);
        }
    }

    pub(super) fn fraction(&self) -> Option<f32> {
        match self.job.total {
            Some(0) => Some(1.0),
            Some(t) => Some(self.job.downloaded as f32 / t as f32),
            None => None,
        }
    }

    /// What the page calls it, as long as that is all there is to tell it by:
    /// the core has no name for the file yet.
    fn page_title(&self) -> Option<&str> {
        let title = self.job.details.title.as_deref()?;
        self.job.dest.is_none().then_some(title)
    }

    /// The name to show, in the window and in a report. The core's own can
    /// be a link with a login and a query, and so can a title.
    pub(super) fn name(&self) -> Cow<'_, str> {
        let link = &self.job.url;
        if self.is_torrent() {
            // A stranger has named it.
            let name = words::shown_name(&self.job.name, link);
            return Cow::Owned(torrents::title(&name).into());
        }
        match self.page_title().and_then(one_line) {
            Some(title) => Cow::Owned(words::shown_name(&title, link).into_owned()),
            None => words::shown_name(&self.job.name, link),
        }
    }

    /// What the file is or will be.
    pub(super) fn kind(&self) -> FileKind {
        let (name, link) = (&self.job.name, &self.job.url);
        let named = |name: &str| FileKind::from_name(&words::shown_name(name, link));
        let Some(title) = self.page_title() else {
            return named(name);
        };
        // A title has no file type, and may end as if it had one. The core
        // calls the download by it, unless a name was chosen for the file.
        let is_song =
            named(link) == FileKind::Audio || (name != title && named(name) == FileKind::Audio);
        self.media.unwrap_or(if is_song {
            FileKind::Audio
        } else {
            FileKind::Video
        })
    }

    pub(super) fn state(&self) -> State {
        match State::of(&self.job) {
            State::ChooseQuality if self.unopened => State::FindingMedia,
            State::ChooseFiles if self.unopened => State::GettingDetails,
            state => state,
        }
    }

    /// What there is to say of it as a torrent, if it is known to be one.
    pub(super) fn torrent(&self) -> Option<&TorrentFacts> {
        self.job.details.torrent.as_ref()
    }

    /// Also a magnet link of which nothing else is known.
    pub(super) fn is_torrent(&self) -> bool {
        self.torrent().is_some() || format::is_magnet(&self.job.url)
    }

    /// Whether its magnet link is all there is to find it by again.
    pub(super) fn has_magnet(&self) -> bool {
        format::is_magnet(&self.job.url)
    }

    /// A torrent that has arrived, and sends or is still to: what it is for
    /// has not ended.
    pub(super) fn is_sending(&self) -> bool {
        self.is_done() && self.torrent().is_some_and(|t| t.seeding_end.is_none())
    }

    /// A torrent that has arrived and has stopped sending for good, until the
    /// user wants it to go on.
    pub(super) fn has_sent(&self) -> bool {
        self.is_done() && self.torrent().is_some_and(|t| t.seeding_end.is_some())
    }

    /// A torrent with a folder of its own on disk, to which the user can have
    /// added files.
    pub(super) fn has_folder(&self) -> bool {
        let several = |t: &TorrentFacts| t.files.is_some_and(|(_, count)| count > 1);
        self.job.dest.is_some() && self.torrent().is_some_and(several)
    }

    /// Which bytes of the file are on disk, and its size: what a bar needs to
    /// give each range its place. The core knows no ranges of a stream, nor
    /// of what has not begun.
    pub(super) fn ranges(&self) -> Option<(&Arc<[JobRange]>, u64)> {
        if self.torrent().is_some() {
            return self.pieces.ranges();
        }
        let total = self.job.total.filter(|&total| total > 0)?;
        let ranges = self.job.details.ranges.as_ref();
        Some((ranges.filter(|ranges| !ranges.is_empty())?, total))
    }

    /// What the bar shows: the ranges on disk, and one from the start where
    /// the core has only a figure.
    pub(super) fn bar(&self) -> Bar {
        let on_disk = |moving: bool| match (self.ranges(), self.fraction()) {
            (Some((ranges, total)), _) => Some(Bar::Ranges {
                ranges: ranges.clone(),
                total,
                moving,
            }),
            (None, Some(fraction)) => Some(Bar::Range {
                fraction,
                moving,
                // Nobody writes at one place of a torrent.
                head: moving && self.connections > 0 && self.torrent().is_none(),
            }),
            (None, None) => None,
        };
        match self.state() {
            // The moment a row turns from live to record is marked on the
            // bar, once; after it a record has no bar.
            State::Done | State::Seeding if self.completing => Bar::Completed,
            State::FindingMedia | State::GettingDetails => Bar::Indeterminate,
            // How far it is stands under the bar, which shows what there is.
            State::Checking => match self.ranges() {
                Some(_) => on_disk(false).unwrap_or(Bar::Empty),
                None => Bar::Empty,
            },
            State::Downloading => on_disk(true).unwrap_or(Bar::Indeterminate),
            // One that has arrived and rests is a record too.
            _ if self.is_done() => Bar::None,
            state if state.is_at_rest() && self.job.downloaded > 0 => {
                on_disk(false).unwrap_or(Bar::Empty)
            }
            state if state.is_at_rest() => Bar::Empty,
            State::Finishing => Bar::Range {
                fraction: 1.0,
                moving: true,
                head: false,
            },
            _ => Bar::None,
        }
    }

    /// The facts after the state word, in order. The last one may be cut.
    /// What the core does not know is left out.
    pub(super) fn facts(&self) -> Vec<String> {
        let details = &self.job.details;
        let host = || self.host();
        let format = || details.format.as_deref().map(format::chosen_format);
        if let Some(torrent) = self.torrent()
            && let Some(facts) = self.torrent_facts(torrent)
        {
            return facts;
        }
        let facts = match self.state() {
            State::Queued => {
                let place = details.queue_position;
                [place.map(words::queue_place), host(), None]
            }
            State::Scheduled => {
                let starts = details.starts_at.and_then(|at| format::starts(at, now()));
                [starts.map(|at| format!("starts {at}")), host(), None]
            }
            // Only a torrent is in one of these.
            State::GettingDetails
            | State::ChooseFiles
            | State::Checking
            | State::Seeding
            | State::FindingMedia
            | State::Paused => [host(), None, None],
            State::ChooseQuality => {
                let length = details.duration_ms.filter(|ms| *ms > 0);
                let length = length.map(|ms| media_length(Duration::from_millis(ms)));
                [host(), length, None]
            }
            // Without a size there is no split into connections to speak of,
            // and the row names only its host.
            State::Downloading if self.job.total.is_none() => [host(), None, None],
            State::Downloading => {
                let several = (self.connections > 1).then_some(self.connections);
                let connections = several.map(|n| format!("{n} connections"));
                [host(), format(), connections]
            }
            State::Done => [host(), format(), None],
            // The fact here is what it is doing, which the core does not
            // say yet.
            State::Finishing => [None, None, None],
            // What to do stands there instead: `hint` and `failure_message`.
            State::NeedsFfmpeg | State::NoNetwork | State::DiskFull | State::Failed => {
                [None, None, None]
            }
        };
        facts.into_iter().flatten().collect()
    }

    /// The facts of a torrent, where it has others than any download.
    fn torrent_facts(&self, torrent: &TorrentFacts) -> Option<Vec<String>> {
        let peers = |none: &str| match torrent.peers {
            0 => none.to_owned(),
            1 => "1 peer".to_owned(),
            n => format!("{} peers", format::count(n)),
        };
        let ratio = || format!("ratio {:.2}", torrent.ratio());
        Some(match self.state() {
            // It has them, and the window looks what is in it.
            State::GettingDetails if self.unopened => Vec::new(),
            State::GettingDetails if torrent.peers == 0 => vec!["looking for peers".to_owned()],
            State::GettingDetails => vec![format!("from {}", peers(""))],
            State::ChooseFiles => {
                let files = torrent.files.map(|(_, count)| match count {
                    1 => "1 file".to_owned(),
                    n => format!("{} files", format::count(n)),
                });
                files
                    .into_iter()
                    .chain(self.job.total.map(format::size))
                    .collect()
            }
            State::Downloading => match torrent.trouble {
                Some(TorrentTrouble::TrackersRefused) => {
                    vec![failures::TRACKERS_REFUSED.to_owned()]
                }
                // It goes on looking: that is no failure.
                _ => vec![peers("no peers yet")],
            },
            State::Checking => match torrent.stage {
                TorrentStage::Checking {
                    checked, pieces, ..
                } if pieces > 0 => {
                    // The one it is at, and never one more than there are.
                    let at = checked.saturating_add(1).min(pieces);
                    let count = |n: u32| format::count(n as usize);
                    vec![format!("piece {} of {}", count(at), count(pieces))]
                }
                _ => Vec::new(),
            },
            State::Seeding => vec![ratio(), peers("no peers")],
            State::Done | State::Paused if self.is_done() => {
                let sent = torrent.uploaded > 0;
                sent.then(ratio).into_iter().collect()
            }
            _ => return None,
        })
    }

    /// The server the link names.
    pub(super) fn host(&self) -> Option<String> {
        let known = self.job.details.host.clone();
        known.or_else(|| format::host(&self.job.url))
    }

    /// The folder its file is in, or will be. `None` before the quality is
    /// chosen: a video and its sound alone can go to different ones. That of
    /// a torrent is known before its files are.
    pub(super) fn folder(&self) -> Option<&Path> {
        let details = &self.job.details;
        if details.awaiting_choice && details.torrent.is_none() {
            return None;
        }
        let known = details.folder.as_deref();
        known.or_else(|| self.job.dest.as_deref()?.parent())
    }

    /// What a failed row says after its state word. It names the folder of
    /// this download, which can be another than that of the next one; only
    /// where the core has not said which it is, it names that one.
    pub(super) fn failure(&self, around: &Surroundings) -> Option<Said> {
        self.failure_detail()?;
        if let Some(sentence) = self.need_now(around) {
            return Some(Said::Text(sentence));
        }
        let (details, host) = (&self.job.details, self.host());
        let room = needs::Room::of(details, around.conditions);
        let own = details.folder.as_deref().map(paths::shown);
        Some(failures::failure(
            details.failure,
            &details.facts,
            &self.job.url,
            host.as_deref(),
            failures::Place {
                folder: own.as_deref().unwrap_or(around.folder),
                is_kept: details.keeps_folder,
                room: &room,
            },
            details.fresh_link,
        ))
    }

    /// The same as one text.
    pub(super) fn failure_message(&self, around: &Surroundings) -> Option<String> {
        Some(self.failure(around)?.text())
    }

    /// The technical text of a failure, as the core gave it. It is for a
    /// log, never for the row.
    pub(super) fn failure_detail(&self) -> Option<&str> {
        match &self.job.state {
            JobState::Failed { reason } => Some(reason),
            _ => None,
        }
    }

    pub(super) fn has_failed(&self) -> bool {
        self.failure_detail().is_some()
    }

    /// Under the bar: the percentage at the left and the bytes at the right.
    pub(super) fn progress_text(&self) -> (Option<String>, Option<String>) {
        let (done, total) = (self.job.downloaded, self.job.total);
        if self.state() == State::Checking {
            let stage = self.torrent().map(|torrent| torrent.stage);
            let percent = match stage {
                Some(TorrentStage::Checking { percent, .. }) => percent,
                _ => 0,
            };
            return (Some(format::percent(percent.into(), 100)), None);
        }
        if self.is_done() {
            return (None, Some(format::size(total.unwrap_or(done))));
        }
        match (self.state(), total) {
            (
                State::FindingMedia
                | State::GettingDetails
                | State::ChooseQuality
                | State::ChooseFiles
                | State::Failed,
                _,
            ) => (None, None),
            // Every byte is in and checked: the one state that says 100%.
            (State::Finishing, Some(total)) => (
                Some(format::PERCENT_COMPLETE.to_owned()),
                Some(format::size(total)),
            ),
            (State::Finishing, None) => (None, Some(format::size(done))),
            (_, Some(total)) => (
                Some(format::percent(done, total)),
                Some(format::of_total(done, total)),
            ),
            // At rest with nothing on disk: that is 0% of any size.
            (state, None) if state.is_at_rest() && done == 0 => {
                (Some(format::PERCENT_NONE.to_owned()), None)
            }
            // Size unknown: there is no percentage, only what has arrived.
            (_, None) => (None, Some(format::size(done))),
        }
    }

    /// The two lines of the last column. A transfer has its speed and, when
    /// it is known, the time left. A done row has only the second line: when
    /// it finished. Every other state leaves the column empty.
    pub(super) fn rate_text(&self, today: Option<Day>) -> (Option<String>, Option<String>) {
        match self.state() {
            State::Downloading => (
                Some(format::speed(self.speed)),
                self.eta.map(format::time_left),
            ),
            State::Seeding => {
                let up = self.up_speed();
                ((up > 0).then(|| words::up_speed(up)), None)
            }
            State::Done => {
                let finished = self.job.details.completed_at.zip(today);
                (
                    None,
                    finished.and_then(|(at, today)| format::when(at, today)),
                )
            }
            _ => (None, None),
        }
    }

    /// Bytes per second that a torrent sends now.
    pub(super) fn up_speed(&self) -> u64 {
        self.torrent().map_or(0, |torrent| torrent.up_speed)
    }

    /// Whether the download has arrived. Only then nothing is lost with its
    /// row: any other takes at least its link with it. A torrent that has
    /// arrived can be seeding, or wait to.
    pub(super) fn is_done(&self) -> bool {
        self.job.state == JobState::Completed
    }

    /// Whether the download waits for the user to pick its quality or its
    /// files.
    pub(super) fn waits(&self) -> bool {
        self.state().is_choice()
    }

    /// Whether the window is to look into what the core waits for.
    pub(super) fn is_unopened(&self) -> bool {
        self.unopened && State::of(&self.job).is_choice()
    }

    /// Whether the download has failed in this window alone. The core has it
    /// waiting for an answer that nobody can give: its page can't be read any
    /// more, or holds more than the core takes. The core has no failure for
    /// that, and never says of one download that it has failed and waits.
    pub(super) fn is_stuck(&self) -> bool {
        self.job.details.awaiting_choice && self.has_failed()
    }

    /// Whether the download has been asked for and nothing has come of it
    /// yet: it waits its turn, or for the server.
    pub(super) fn is_awaiting_answer(&self) -> bool {
        matches!(
            self.state(),
            State::Queued | State::FindingMedia | State::GettingDetails
        )
    }

    /// The file with its small picture, if there is one.
    pub(super) fn picture(&self) -> Option<&Path> {
        let picture = self.job.details.picture.as_ref();
        picture.map(|picture| picture.path.as_path())
    }

    /// Whether pausing would keep it from going on.
    fn can_pause(&self) -> bool {
        self.job.state.can_pause()
            || self.job.details.waits_for_network
            || (self.is_sending() && self.state() != State::Paused)
    }

    /// The first thing to do with this row.
    pub(super) fn action(&self) -> Option<Action> {
        match self.state() {
            State::Queued | State::Scheduled => Some(Action::StartNow),
            State::Downloading | State::Checking | State::Seeding => Some(Action::Pause),
            // Cancelling takes the row off the list. A download that is being
            // tried again has kept what it had on disk, and must not lose it
            // that way.
            State::FindingMedia | State::GettingDetails if self.job.downloaded > 0 => {
                Some(Action::Pause)
            }
            State::FindingMedia | State::GettingDetails => Some(Action::Cancel),
            State::ChooseQuality | State::ChooseFiles => Some(Action::Choose),
            State::Paused => Some(Action::Resume),
            State::Finishing => None,
            State::Done => Some(Action::Reveal),
            State::NeedsFfmpeg => Some(Action::Settings),
            State::Failed if self.needs_login() => Some(Action::ImportCookies),
            State::Failed if self.needs_fresh_link() => Some(Action::FreshLink),
            State::NoNetwork | State::DiskFull | State::Failed => Some(Action::Retry),
        }
    }

    /// Whether the first button takes the row away.
    fn has_cancel(&self) -> bool {
        self.action() == Some(Action::Cancel)
    }

    /// Whether More is the button at the row's end. On a row that needs its
    /// user that is Retry, "Settings…", "Import cookies…", "Get a fresh link"
    /// or "Choose…", and More stands before it.
    pub(super) fn is_more_last(&self) -> bool {
        let action = self.action();
        !matches!(
            action,
            Some(
                Action::Retry
                    | Action::Settings
                    | Action::ImportCookies
                    | Action::FreshLink
                    | Action::Choose
            )
        )
    }
}

/// The columns a row has room for. Columns leave whole as the window
/// narrows; the name never gives up its least width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Columns {
    /// Name, progress, rate and the actions.
    #[default]
    Full,
    /// The actions leave their column and are drawn over the row's end
    /// while the pointer is on it.
    NoActions,
    /// As `NoActions`, with a narrower bar and only the percentage under it.
    Narrow,
}

impl Columns {
    /// For a width of the main column, the window less the sidebar.
    pub(super) fn for_width(main_column: f32) -> Self {
        if main_column >= ROW_BREAK_ACTIONS {
            Self::Full
        } else if main_column >= ROW_BREAK_PROGRESS {
            Self::NoActions
        } else {
            Self::Narrow
        }
    }

    pub(super) fn has_actions(self) -> bool {
        self == Self::Full
    }

    /// The columns after Progress, for a row that uses them as one.
    pub(super) fn rate_and_actions_width(self) -> f32 {
        if self.has_actions() {
            COL_RATE_W + SP_16 + COL_ACTIONS_W
        } else {
            COL_RATE_W
        }
    }

    pub(super) fn progress_width(self) -> f32 {
        match self {
            Self::Full | Self::NoActions => COL_PROGRESS_W,
            Self::Narrow => COL_PROGRESS_NARROW_W,
        }
    }

    /// Whether the bytes fit under the bar beside the percentage.
    pub(super) fn shows_bytes(self) -> bool {
        self != Self::Narrow
    }
}

/// The left of the status bar: how many items are listed, how many of them
/// are selected and how much is still to come, with a part that is zero
/// left out.
pub(super) fn status_text(items: usize, selected: usize, bytes_left: u64) -> String {
    let mut parts = Vec::new();
    if items > 0 {
        parts.push(format::items(items));
    }
    if selected > 0 {
        parts.push(format!("{} selected", format::count(selected)));
    }
    if bytes_left > 0 {
        parts.push(format!("{} left", format::size(bytes_left)));
    }
    parts.join(SEPARATOR)
}

/// Between facts on one line.
pub(super) const SEPARATOR: &str = " · ";

/// Whether the link field holds something that reads as a link, so it is
/// set as a machine string. Nothing is checked: the core decides what a
/// link is when it is added.
pub(super) fn looks_like_link(text: &str) -> bool {
    text.contains("://") || text.split_whitespace().any(format::is_magnet)
}

/// The links in a text that was typed or pasted, which stand between spaces
/// or on lines of their own. Whatever stands between them is given to the core
/// as well: it may have been meant as one. A text without a link in it is one
/// thing that is none.
pub(super) fn links_in(text: &str) -> Vec<&str> {
    if looks_like_link(text) {
        text.split_whitespace().collect()
    } else {
        Some(text.trim())
            .filter(|text| !text.is_empty())
            .into_iter()
            .collect()
    }
}

/// What a row's bar shows.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Bar {
    /// No bar at all: the row is a record.
    None,
    /// The track alone: nothing is on disk yet.
    Empty,
    /// Work is going on and there is no number for it.
    Indeterminate,
    /// The whole track in the colour of a finished download, held and then
    /// faded out: the download has just completed.
    Completed,
    /// One range from the start of the file.
    Range {
        fraction: f32,
        /// Drawn as live (transferring or finishing) or as at rest.
        moving: bool,
        /// A connection is writing at the end of the range.
        head: bool,
    },
    /// The ranges of the file that are on disk, and where more is written.
    Ranges {
        ranges: Arc<[JobRange]>,
        /// The size of the file.
        total: u64,
        /// As above.
        moving: bool,
    },
}

/// The first action of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Pause,
    Resume,
    /// Start it before its turn or its time.
    StartNow,
    Retry,
    /// Go to where it is said how to get what the download needs.
    Settings,
    /// Take the user's login for the site from a file.
    ImportCookies,
    /// Open its page, where the browser gets another link.
    FreshLink,
    /// Pick the quality the download waits for.
    Choose,
    /// Stop reading the page and take the row away. Only while nothing is
    /// on disk: a download with something to keep is paused instead.
    Cancel,
    /// Show the finished file in its folder.
    Reveal,
}

impl Action {
    /// What the button's tooltip says.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::StartNow => "Start now",
            Self::Retry => "Retry",
            Self::Settings => "Settings…",
            Self::ImportCookies => "Import cookies…",
            Self::FreshLink => "Get a fresh link",
            Self::Choose => "Choose quality…",
            Self::Cancel => "Cancel",
            Self::Reveal => words::SHOW_IN_FOLDER,
        }
    }

    pub(super) fn icon(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume | Self::StartNow => "play",
            Self::Retry => "retry",
            Self::Settings => "settings",
            Self::ImportCookies | Self::FreshLink => "link",
            Self::Choose => "download",
            Self::Cancel => "close",
            Self::Reveal => "folder",
        }
    }
}

/// The sidebar's filters. Every state is in exactly one of the four below
/// All, so a download can always be found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Filter {
    All,
    Active,
    Paused,
    Done,
    NeedsAttention,
}

impl Filter {
    pub(super) const EVERY: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Paused,
        Self::Done,
        Self::NeedsAttention,
    ];

    /// The filter under this one, or over it. The first and the last are the
    /// ends.
    pub(super) fn beside(self, down: bool) -> Self {
        let at = Self::EVERY.iter().position(|&other| other == self);
        let to = at.map(|at| if down { at + 1 } else { at.saturating_sub(1) });
        to.and_then(|to| Self::EVERY.get(to).copied())
            .unwrap_or(self)
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active",
            Self::Paused => "Paused",
            Self::Done => "Done",
            Self::NeedsAttention => "Needs attention",
        }
    }

    pub(super) fn icon(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::NeedsAttention => "warning",
        }
    }

    /// What the list says when this filter holds nothing. All has an empty
    /// state of its own.
    pub(super) fn empty_text(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Active => Some("Nothing is downloading."),
            Self::Paused => Some("No paused downloads."),
            Self::Done => Some("No finished downloads yet."),
            Self::NeedsAttention => Some("Nothing needs attention."),
        }
    }

    pub(super) fn matches(self, state: State) -> bool {
        self == Self::All || self == Self::of(state)
    }

    /// The one filter below All that holds this state.
    fn of(state: State) -> Self {
        match state {
            // Waiting for a slot counts as active: it will start by itself.
            // Nobody has paused a download that waits for its quality.
            State::Queued
            | State::FindingMedia
            | State::GettingDetails
            | State::ChooseQuality
            | State::ChooseFiles
            | State::Checking
            | State::Downloading
            | State::Finishing
            | State::Seeding => Self::Active,
            State::Paused | State::Scheduled => Self::Paused,
            State::Done => Self::Done,
            State::NeedsFfmpeg | State::NoNetwork | State::DiskFull | State::Failed => {
                Self::NeedsAttention
            }
        }
    }
}

/// What a download is doing, in the fixed words the window uses for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Queued,
    /// It waits for its time.
    Scheduled,
    FindingMedia,
    /// A magnet link whose peers are asked what is in it.
    GettingDetails,
    /// Read, and waiting for the user to say what to download.
    ChooseQuality,
    /// The same of a torrent.
    ChooseFiles,
    /// It is looked at what there is of a torrent on disk.
    Checking,
    Downloading,
    Paused,
    Finishing,
    Done,
    /// A torrent that has arrived, and sends to others.
    Seeding,
    Failed,
    // It has failed too, and these three are named after what there has to be
    // for another try. They keep their bar.
    NeedsFfmpeg,
    NoNetwork,
    DiskFull,
}

/// Which of the state colours a state is written in. The colours themselves
/// belong to the theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Downloading,
    Paused,
    Queued,
    Done,
    Failed,
    Warning,
}

impl State {
    fn of(job: &JobView) -> Self {
        let details = &job.details;
        let is_full = matches!(details.facts.disk, Some(DiskProblem::Full { .. }));
        if let Some(torrent) = &details.torrent
            && let Some(state) = Self::of_torrent(job, torrent)
        {
            return state;
        }
        match &job.state {
            // To the core it is one more that is stopped.
            JobState::Paused if job.details.awaiting_choice => Self::ChooseQuality,
            JobState::Queued if details.scheduled => Self::Scheduled,
            JobState::Queued => Self::Queued,
            JobState::Probing => Self::FindingMedia,
            JobState::Downloading => Self::Downloading,
            JobState::Paused => Self::Paused,
            JobState::Finalizing => Self::Finishing,
            JobState::Completed => Self::Done,
            JobState::Failed { .. } if details.waits_for_network => Self::NoNetwork,
            JobState::Failed { .. } => match details.failure {
                Some(FailureKind::NeedsFfmpeg) => Self::NeedsFfmpeg,
                Some(FailureKind::Disk) if is_full => Self::DiskFull,
                _ => Self::Failed,
            },
        }
    }

    /// The states only a torrent has, and what one that has arrived is doing.
    fn of_torrent(job: &JobView, torrent: &TorrentFacts) -> Option<Self> {
        let is_checking = matches!(torrent.stage, TorrentStage::Checking { .. });
        Some(match &job.state {
            JobState::Paused if job.details.awaiting_choice => Self::ChooseFiles,
            JobState::Probing if torrent.files.is_none() => Self::GettingDetails,
            // What it gets is known, and next it looks what there is of it.
            JobState::Probing => Self::Checking,
            JobState::Downloading if is_checking => Self::Checking,
            JobState::Completed if torrent.seeding_end.is_some() => Self::Done,
            JobState::Completed if torrent.is_seeding_paused => Self::Paused,
            JobState::Completed if is_checking => Self::Checking,
            JobState::Completed if job.details.scheduled => Self::Scheduled,
            JobState::Completed => Self::Seeding,
            _ => return None,
        })
    }

    /// Waiting for the user to say what to download.
    pub(super) fn is_choice(self) -> bool {
        matches!(self, Self::ChooseQuality | Self::ChooseFiles)
    }

    /// Stopped until something is there that the user can see to, or that
    /// comes back by itself.
    pub(super) fn needs_action(self) -> bool {
        matches!(self, Self::NeedsFfmpeg | Self::NoNetwork | Self::DiskFull)
    }

    /// Nothing goes on, and what is on disk is still to be added to.
    fn is_at_rest(self) -> bool {
        matches!(self, Self::Queued | Self::Scheduled | Self::Paused) || self.needs_action()
    }

    /// The same word in the row, the sidebar and anywhere else.
    pub(super) fn word(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Scheduled => "Scheduled",
            Self::FindingMedia => "Finding media",
            Self::GettingDetails => "Getting details",
            Self::ChooseQuality => "Choose quality",
            Self::ChooseFiles => "Choose files",
            Self::Checking => "Checking",
            Self::Downloading => "Downloading",
            Self::Paused => "Paused",
            Self::Finishing => "Finishing",
            Self::Done => "Done",
            Self::Seeding => "Seeding",
            Self::Failed => "Failed",
            Self::NeedsFfmpeg => "Needs ffmpeg",
            Self::NoNetwork => "No network",
            Self::DiskFull => "Disk full",
        }
    }

    /// The 12 px mark before the word. Each has its own outline, so a state
    /// reads without colour; the working states share the spinner and the
    /// word tells them apart.
    pub(super) fn mark(self) -> &'static str {
        match self {
            Self::Queued | Self::Scheduled | Self::ChooseQuality | Self::ChooseFiles => {
                "mark-queued"
            }
            Self::FindingMedia | Self::GettingDetails | Self::Checking | Self::Finishing => {
                "mark-spinner"
            }
            Self::Downloading => "mark-down",
            Self::Seeding => "mark-up",
            Self::Paused => "mark-paused",
            Self::Done => "mark-done",
            Self::Failed => "mark-failed",
            Self::NeedsFfmpeg | Self::NoNetwork | Self::DiskFull => "mark-warning",
        }
    }

    /// Working, with no number to show for it: the mark turns.
    pub(super) fn is_busy(self) -> bool {
        matches!(
            self,
            Self::FindingMedia | Self::GettingDetails | Self::Checking | Self::Finishing
        )
    }

    pub(super) fn tone(self) -> Tone {
        match self {
            Self::FindingMedia
            | Self::GettingDetails
            | Self::Checking
            | Self::Downloading
            | Self::Finishing => Tone::Downloading,
            Self::Paused | Self::Seeding | Self::Scheduled => Tone::Paused,
            Self::Queued | Self::ChooseQuality | Self::ChooseFiles => Tone::Queued,
            Self::Done => Tone::Done,
            Self::Failed => Tone::Failed,
            Self::NeedsFfmpeg | Self::NoNetwork | Self::DiskFull => Tone::Warning,
        }
    }
}

/// Which rows are selected, by download, so an update, a filter or a new
/// row on top changes nothing about it.
///
/// Rows a filter hides stay selected and are selected again when it shows
/// them, but nothing acts on what cannot be seen: every action takes
/// [`Selection::shown`], and a new selection made by hand starts from the
/// rows on screen. `order` is always the rows on screen, from the top.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Selection {
    ids: HashSet<JobId>,
    /// Where a range starts: the row last clicked or moved to.
    anchor: Option<JobId>,
    /// The row the keyboard is on.
    cursor: Option<JobId>,
}

/// Which way an arrow key moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Up,
    Down,
}

impl Selection {
    pub(super) fn contains(&self, id: JobId) -> bool {
        self.ids.contains(&id)
    }

    pub(super) fn cursor(&self) -> Option<JobId> {
        self.cursor
    }

    /// The selected rows that are on screen, from the top.
    pub(super) fn shown(&self, order: &[JobId]) -> Vec<JobId> {
        let selected = order.iter().filter(|id| self.ids.contains(id));
        selected.copied().collect()
    }

    /// A click: this row and no other.
    pub(super) fn select(&mut self, id: JobId) {
        self.ids = HashSet::from([id]);
        self.anchor = Some(id);
        self.cursor = Some(id);
    }

    /// A click with the platform's modifier: this row changes, the others
    /// on screen stay as they are.
    pub(super) fn toggle(&mut self, id: JobId, order: &[JobId]) {
        self.ids = self.shown(order).into_iter().collect();
        if !self.ids.remove(&id) {
            self.ids.insert(id);
        }
        self.anchor = Some(id);
        self.cursor = Some(id);
    }

    /// A click with Shift: every row from the one last chosen to this one.
    /// The start stays, so a second Shift-click changes the same range.
    pub(super) fn select_to(&mut self, id: JobId, order: &[JobId]) {
        let place = |id| order.iter().position(|&other| other == id);
        let start = self.anchor.and_then(place);
        let (Some(start), Some(end)) = (start, place(id)) else {
            return self.select(id);
        };
        let range = start.min(end)..=start.max(end);
        self.ids = order[range].iter().copied().collect();
        self.cursor = Some(id);
    }

    pub(super) fn select_all(&mut self, order: &[JobId]) {
        self.ids = order.iter().copied().collect();
        let on_screen = |id: &JobId| order.contains(id);
        self.anchor = self.anchor.filter(on_screen).or(order.first().copied());
        self.cursor = self.cursor.filter(on_screen).or(order.first().copied());
    }

    /// The keyboard arrives in the list: on the selected row it was on, else
    /// on the first selected row. With none selected it selects the first
    /// row. Returns the row it is on.
    pub(super) fn land(&mut self, order: &[JobId]) -> Option<JobId> {
        let shown = self.shown(order);
        let on = self.cursor.filter(|id| shown.contains(id));
        if let Some(id) = on.or(shown.first().copied()) {
            self.cursor = Some(id);
            return Some(id);
        }
        let id = order.first().copied()?;
        self.select(id);
        Some(id)
    }

    /// An arrow key: the next row that way and no other, stopping at the
    /// ends. When the row the keyboard is on is not selected (its
    /// neighbour left, or it was just taken out of the selection), the
    /// first press selects it. Returns the row it is on.
    pub(super) fn step(&mut self, step: Step, order: &[JobId]) -> Option<JobId> {
        let at = self
            .cursor
            .and_then(|id| order.iter().position(|&other| other == id));
        let Some(at) = at else {
            return self.land(order);
        };
        let to = if !self.ids.contains(&order[at]) {
            at
        } else {
            match step {
                Step::Up => at.saturating_sub(1),
                Step::Down => (at + 1).min(order.len() - 1),
            }
        };
        self.select(order[to]);
        Some(order[to])
    }

    /// The rows on screen were `before` and are `after` now: one left the
    /// list or the filter. The keyboard, and the start of a range, go from
    /// it to the row that takes its place. That one is not selected: a key
    /// pressed twice must not act on a row nobody chose.
    pub(super) fn follow(&mut self, before: &[JobId], after: &[JobId]) {
        for place in [&mut self.anchor, &mut self.cursor] {
            let Some(at) = place.and_then(|id| before.iter().position(|&other| other == id)) else {
                continue;
            };
            // The row itself, if it is still there.
            let (above, below) = before.split_at(at);
            let next = below.iter().chain(above.iter().rev());
            if let Some(&id) = next.into_iter().find(|id| after.contains(id)) {
                *place = Some(id);
            }
        }
    }

    /// A download is gone. Asked after [`Selection::follow`], so the
    /// keyboard has left it if there is another row to be on.
    pub(super) fn forget(&mut self, id: JobId) {
        self.ids.remove(&id);
        self.anchor = self.anchor.filter(|&other| other != id);
        self.cursor = self.cursor.filter(|&other| other != id);
    }

    /// The list was read again: what is no longer in it is forgotten.
    pub(super) fn keep(&mut self, exists: impl Fn(JobId) -> bool) {
        self.ids.retain(|&id| exists(id));
        self.anchor = self.anchor.filter(|&id| exists(id));
        self.cursor = self.cursor.filter(|&id| exists(id));
    }
}

/// What pausing or resuming a selection does: one direction for all of it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Toggle {
    Pause(Vec<JobId>),
    Resume(Vec<JobId>),
}

/// What a dialog asks before something is lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Question {
    pub(super) title: String,
    pub(super) body: String,
    /// The verb of the title, on the button that does it.
    pub(super) action: &'static str,
    /// A checkbox that offers to delete finished files as well.
    pub(super) option: Option<&'static str>,
    /// Something is lost by it.
    pub(super) is_danger: bool,
}

/// How many downloads each filter holds, counted in one pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) all: usize,
    pub(super) active: usize,
    pub(super) paused: usize,
    pub(super) done: usize,
    pub(super) attention: usize,
    /// How many of those that need attention have failed for good.
    pub(super) failed: usize,
}

impl Counts {
    pub(super) fn of(self, filter: Filter) -> usize {
        match filter {
            Filter::All => self.all,
            Filter::Active => self.active,
            Filter::Paused => self.paused,
            Filter::Done => self.done,
            Filter::NeedsAttention => self.attention,
        }
    }

    fn add(&mut self, state: State) {
        self.all += 1;
        match Filter::of(state) {
            Filter::All => {}
            Filter::Active => self.active += 1,
            Filter::Paused => self.paused += 1,
            Filter::Done => self.done += 1,
            Filter::NeedsAttention => self.attention += 1,
        }
        if state == State::Failed {
            self.failed += 1;
        }
    }
}

fn ids_of(rows: &[&Row]) -> Vec<JobId> {
    rows.iter().map(|row| row.job.id).collect()
}

/// Where a download stands among the others, the oldest first: where the core
/// lists it after the next start too. The items of a list are in the place of
/// the link that led to them, and in the order they have there.
fn place_of(job: &JobView) -> (i64, JobId, &[usize]) {
    let list = job.details.playlist.as_ref();
    let link = list.and_then(|list| list.root).unwrap_or(job.id);
    let path = list.map_or(&[][..], |list| &list.path);
    (job.created_at, link, path)
}

/// Whether the window has the core's list. Without it there are no rows, and
/// that says nothing about what there is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Known {
    /// Asked for and not here yet.
    #[default]
    NotYet,
    Yes,
    /// The core could not say.
    Unreadable,
}

/// What the list area shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Area {
    /// The downloads the filter holds.
    Rows,
    /// Nothing at all: the list has not arrived, so there is nothing true
    /// to say about it.
    Blank,
    /// That the list could not be read.
    Unreadable,
    /// That there is no download yet, under whatever filter.
    NoDownloads,
    /// One line: there are downloads, and none of them under this filter.
    EmptyFilter(&'static str),
}

/// Every download the core knows, oldest first, kept current from its events.
#[derive(Debug, Default)]
pub(super) struct Downloads {
    known: Known,
    rows: Vec<Row>,
    /// Bytes per second over all downloads; 0 is no limit.
    speed_limit: u64,
}

impl Downloads {
    pub(super) fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Whether the core's list is here. Until it is, the window makes no
    /// claim: no counts, no "Idle", no empty list.
    pub(super) fn is_known(&self) -> bool {
        self.known == Known::Yes
    }

    pub(super) fn area(&self, filter: Filter) -> Area {
        match self.known {
            Known::NotYet => Area::Blank,
            Known::Unreadable => Area::Unreadable,
            Known::Yes if self.rows.iter().any(|r| filter.matches(r.state())) => Area::Rows,
            Known::Yes => match filter.empty_text() {
                Some(text) if !self.rows.is_empty() => Area::EmptyFilter(text),
                _ => Area::NoDownloads,
            },
        }
    }

    /// Replaces everything with a fresh list from the core. What waits in
    /// the first one waits from an earlier run, and starts nothing by itself.
    pub(super) fn reset(&mut self, jobs: Vec<JobView>) {
        let is_first = !self.is_known();
        self.known = Known::Yes;
        // What the window knows and the core doesn't stays.
        let before = std::mem::take(&mut self.rows).into_iter();
        let mut before: HashMap<JobId, Row> = before.map(|row| (row.job.id, row)).collect();
        let row = |job: JobView| match before.remove(&job.id) {
            Some(mut row) if row.job.details.awaiting_choice => {
                row.set_job(job);
                row
            }
            Some(was) => {
                let state = was.state();
                let mut row = Row {
                    history: was.history,
                    unopened: State::of(&job).is_choice(),
                    pieces: was.pieces,
                    ..Row::new(job)
                };
                if row.state() != state {
                    row.log_state();
                }
                row
            }
            None if is_first => {
                let mut row = Row::new(job);
                row.log_failed_before();
                row
            }
            None => Row::told(job),
        };
        self.rows = jobs.into_iter().map(row).collect();
    }

    /// The core could not give its list. Rows from an earlier one go too:
    /// nothing keeps them true any more.
    pub(super) fn set_unreadable(&mut self) {
        self.known = Known::Unreadable;
        self.rows.clear();
    }

    /// Applies one event. Returns whether anything on screen may have changed.
    /// An event is a change to a list: without one it would make a list of
    /// one download out of nothing.
    pub(super) fn apply(&mut self, event: CoreEvent) -> bool {
        if !self.is_known() {
            return false;
        }
        match event {
            CoreEvent::Added(job) => match self.position(job.id) {
                Some(i) => self.rows[i].set_job(job),
                None => {
                    // At the end, or in the middle for the items of a list.
                    let place = place_of(&job);
                    let before = self.rows.iter().rposition(|r| place_of(&r.job) <= place);
                    let at = before.map_or(0, |i| i + 1);
                    self.rows.insert(at, Row::told(job));
                }
            },
            CoreEvent::Changed(mut job) => {
                if let Some(i) = self.position(job.id) {
                    let row = &mut self.rows[i];
                    // Saved progress lags the live numbers; don't jump back.
                    // The ranges are those of the number.
                    // What is told of a torrent is as new as its numbers.
                    if job.state.is_active() && job.details.torrent.is_none() {
                        let live = &row.job;
                        if live.downloaded > job.downloaded || job.details.ranges.is_none() {
                            job.details.ranges = live.details.ranges.clone();
                        }
                        job.downloaded = live.downloaded.max(job.downloaded);
                    }
                    // Only a transfer has a speed. Finding media and
                    // finishing are work too, and move no bytes.
                    if job.state != JobState::Downloading {
                        row.speed = 0;
                        row.eta = None;
                        row.connections = 0;
                    }
                    // Completing starts with the change to done and lasts
                    // while the row stays done, until the view ends it.
                    row.completing = job.state == JobState::Completed
                        && (row.completing || row.job.state != JobState::Completed);
                    row.set_job(job);
                }
            }
            CoreEvent::Removed(id) => self.rows.retain(|r| r.job.id != id),
            CoreEvent::Progress(batch) => {
                for p in batch {
                    self.progress(&p);
                }
            }
            CoreEvent::Settings(settings) => return self.set_settings(&settings),
            // The window keeps them beside the list.
            CoreEvent::Conditions(_) => return false,
            // Not shown yet.
            CoreEvent::Queues(_) => return false,
            // They change nothing in the list.
            CoreEvent::Finished { .. } | CoreEvent::AllFinished(_) | CoreEvent::MoreToDo => {
                return false;
            }
        }
        true
    }

    /// The download an event reports as failed, if it had not failed
    /// before: its name as it is shown and the technical text of the failure.
    /// One that waits for the network has not failed for good: it goes on by
    /// itself. Asked before the event is applied.
    pub(super) fn newly_failed<'a>(&self, event: &'a CoreEvent) -> Option<(String, &'a str)> {
        let (CoreEvent::Added(job) | CoreEvent::Changed(job)) = event else {
            return None;
        };
        let waits = |job: &JobView| job.details.waits_for_network;
        let known = self
            .get(job.id)
            .is_some_and(|row| row.has_failed() && !waits(&row.job));
        match &job.state {
            JobState::Failed { reason } if !known && !waits(job) => {
                Some((Row::new(job.clone()).name().into_owned(), reason))
            }
            _ => None,
        }
    }

    /// The download an event reports as done, if it was not done before:
    /// the one whose completion step starts with this event. Asked before
    /// the event is applied. A download that was already done when the
    /// window first heard of it does not count.
    pub(super) fn newly_done(&self, event: &CoreEvent) -> Option<JobId> {
        let CoreEvent::Changed(job) = event else {
            return None;
        };
        let was = &self.rows[self.position(job.id)?].job.state;
        (job.state == JobState::Completed && *was != JobState::Completed).then_some(job.id)
    }

    /// Ends the completion step of a download: its row is a record from now
    /// on. Returns whether anything on screen changed.
    pub(super) fn end_completion(&mut self, id: JobId) -> bool {
        match self.position(id) {
            Some(i) => std::mem::take(&mut self.rows[i].completing),
            None => false,
        }
    }

    /// Takes the core's settings. Returns whether anything shown changed.
    pub(super) fn set_settings(&mut self, settings: &Settings) -> bool {
        let limit = settings.limit_download.bytes_per_second().unwrap_or(0);
        std::mem::replace(&mut self.speed_limit, limit) != limit
    }

    /// The speed limit over all downloads, if one is set.
    pub(super) fn speed_limit(&self) -> Option<u64> {
        (self.speed_limit > 0).then_some(self.speed_limit)
    }

    /// Notes the speed of each download, once a second.
    pub(super) fn second(&mut self, now: Instant, at: i64) {
        for row in &mut self.rows {
            let runs = row.job.state == JobState::Downloading;
            let running = runs.then_some((row.speed, row.job.downloaded));
            row.history.second(running, now, at);
        }
    }

    fn progress(&mut self, p: &JobProgress) {
        let Some(i) = self.position(p.id) else {
            return;
        };
        let row = &mut self.rows[i];
        // Until the server has answered the core has nothing to say of the
        // file, and what was on disk before still is.
        if p.downloaded > 0 || p.connections > 0 || p.ranges.is_some() {
            row.job.downloaded = p.downloaded;
            row.job.details.ranges = p.ranges.clone();
        }
        if p.total.is_some() {
            row.job.total = p.total;
        }
        row.speed = p.speed;
        row.eta = p.eta_secs;
        row.connections = p.connections;
    }

    pub(super) fn position(&self, id: JobId) -> Option<usize> {
        self.rows.iter().position(|r| r.job.id == id)
    }

    /// Bytes per second over the downloads that are transferring. A speed
    /// reported late for a download that has since stopped is not counted,
    /// so the meter never draws a speed beside "Idle".
    pub(super) fn total_speed(&self) -> u64 {
        self.rows
            .iter()
            .filter(|r| r.job.state == JobState::Downloading)
            .map(|r| r.speed)
            .sum()
    }

    /// Bytes per second that all torrents send together.
    pub(super) fn total_up_speed(&self) -> u64 {
        self.rows.iter().map(Row::up_speed).sum()
    }

    /// Bytes still to come for the downloads that are under way or waiting
    /// for a slot. A download of unknown size adds nothing.
    pub(super) fn bytes_left(&self) -> u64 {
        self.rows
            .iter()
            .filter(|r| Filter::Active.matches(r.state()) && !r.waits())
            .filter_map(|r| Some(r.job.total?.saturating_sub(r.job.downloaded)))
            .sum()
    }

    pub(super) fn get(&self, id: JobId) -> Option<&Row> {
        self.position(id).map(|i| &self.rows[i])
    }

    /// The downloads a filter holds, in the order they are listed.
    pub(super) fn order(&self, filter: Filter) -> Vec<JobId> {
        let visible = self.visible(filter);
        visible.into_iter().map(|i| self.rows[i].job.id).collect()
    }

    /// The rows on screen were `before` and are `after` now. Notes the time
    /// for each that has another place, or had none: it may have come under
    /// a pointer that rests.
    pub(super) fn note_moved(&mut self, before: &[JobId], after: &[JobId], now: Instant) {
        for (at, &id) in after.iter().enumerate() {
            if before.get(at) != Some(&id)
                && let Some(i) = self.position(id)
            {
                self.rows[i].remove_moved = Some(now);
            }
        }
    }

    /// What Space does to these downloads: while any of them can be paused
    /// it pauses, otherwise it resumes, and tries a failed one again. None
    /// when neither would do anything.
    pub(super) fn toggle(&self, ids: &[JobId]) -> Option<Toggle> {
        let some = |ids: Vec<JobId>| (!ids.is_empty()).then_some(ids);
        some(self.pausable(ids))
            .map(Toggle::Pause)
            .or_else(|| some(self.resumable(ids)).map(Toggle::Resume))
    }

    /// Those of these downloads that can be paused. Waiting ones first:
    /// pausing a running one frees its place, and one that waits would start
    /// just to be paused. With one of them there one that waits for the
    /// network is paused as well: it would go on by itself. Alone it is tried
    /// again, as its button does.
    pub(super) fn pausable(&self, ids: &[JobId]) -> Vec<JobId> {
        let mut pause = self.those(ids, Row::can_pause);
        let waits = |row: &&Row| row.job.details.waits_for_network && !row.job.state.can_pause();
        if pause.iter().all(waits) {
            pause.clear();
        }
        pause.sort_by_key(|row| row.job.state.is_active());
        ids_of(&pause)
    }

    /// Those that can be resumed, or tried again. They are listed newest
    /// first; the oldest is first in the queue. One that waits for its
    /// quality goes on with an answer and not without.
    pub(super) fn resumable(&self, ids: &[JobId]) -> Vec<JobId> {
        let can = |row: &Row| row.state() == State::Paused || row.has_failed();
        let resume = self.those(ids, can);
        ids_of(&resume.into_iter().rev().collect::<Vec<_>>())
    }

    /// Those that wait for their turn or for their time, the oldest first.
    pub(super) fn queued(&self, ids: &[JobId]) -> Vec<JobId> {
        let waits = |row: &Row| matches!(row.state(), State::Queued | State::Scheduled);
        let queued = self.those(ids, waits);
        ids_of(&queued.into_iter().rev().collect::<Vec<_>>())
    }

    /// Every download that waits for its quality, the oldest first.
    pub(super) fn waiting(&self) -> Vec<JobId> {
        let waiting = self.rows.iter().filter(|row| row.waits());
        waiting.map(|row| row.job.id).collect()
    }

    /// Those of these downloads that wait for their quality, the oldest
    /// first as they are asked about.
    pub(super) fn waiting_of(&self, ids: &[JobId]) -> Vec<JobId> {
        let mut waiting = self.waiting();
        waiting.retain(|id| ids.contains(id));
        waiting
    }

    pub(super) fn waits(&self, id: JobId) -> bool {
        self.get(id).is_some_and(Row::waits)
    }

    /// Those the window is to look into.
    pub(super) fn unopened(&self) -> Vec<JobId> {
        let unopened = self.rows.iter().filter(|row| row.is_unopened());
        unopened.map(|row| row.job.id).collect()
    }

    pub(super) fn is_unopened(&self, id: JobId) -> bool {
        self.get(id).is_some_and(Row::is_unopened)
    }

    /// Notes whether it is for the user to say what becomes of a download
    /// that waits, or for the window.
    pub(super) fn leave_to_user(&mut self, id: JobId, is_users: bool) {
        if let Some(i) = self.position(id) {
            self.rows[i].change(|row| row.unopened = !is_users);
        }
    }

    pub(super) fn row_mut(&mut self, id: JobId) -> Option<&mut Row> {
        let at = self.position(id)?;
        self.rows.get_mut(at)
    }

    /// Notes what there is on the page the download is about.
    pub(super) fn note_media(&mut self, id: JobId, media: FileKind) {
        if let Some(i) = self.position(id) {
            self.rows[i].media = Some(media);
        }
    }

    /// Forgets that the download failed in this window. Returns it as the
    /// core has it, for the list to take: the window looks into it once more.
    pub(super) fn let_wait_again(&mut self, id: JobId) -> Option<JobView> {
        let i = self.position(id)?;
        let row = self.rows.get_mut(i).filter(|row| row.is_stuck())?;
        let mut job = row.job.clone();
        job.state = JobState::Paused;
        job.details.failure = None;
        job.details.facts = FailureFacts::default();
        row.job.details.awaiting_choice = false;
        Some(job)
    }

    /// Those of these downloads that are in the list.
    pub(super) fn present(&self, ids: &[JobId]) -> Vec<JobId> {
        ids_of(&self.those(ids, |_| true))
    }

    /// The failed ones of these downloads, the oldest first as they are tried
    /// again.
    pub(super) fn failed(&self, ids: &[JobId]) -> Vec<JobId> {
        let failed = self.those(ids, Row::has_failed);
        ids_of(&failed.into_iter().rev().collect::<Vec<_>>())
    }

    /// The finished one to open or to show: the one the keyboard is on, or
    /// the first of them.
    pub(super) fn finished(&self, ids: &[JobId], cursor: Option<JobId>) -> Option<JobId> {
        let done = self.with_file(ids);
        let on = cursor.filter(|id| done.contains(id));
        on.or(done.first().copied())
    }

    /// The finished ones that have a file to delete.
    pub(super) fn with_file(&self, ids: &[JobId]) -> Vec<JobId> {
        ids_of(&self.those(ids, |row| row.is_done() && row.job.dest.is_some()))
    }

    /// What is asked before these downloads leave the list, or `None` when
    /// all of them are done and nothing is asked. A torrent that still sends
    /// is not done.
    pub(super) fn remove_question(&self, ids: &[JobId]) -> Option<Question> {
        let unfinished = self.those(ids, |row| !row.is_done());
        let sending = self.those(ids, Row::is_sending).len();
        let only = match self.those(ids, |_| true)[..] {
            [row] => Some(row.name()),
            _ => None,
        };
        let (count, only) = (ids.len(), only.as_deref());
        if unfinished.is_empty() {
            let folders = !self.those(ids, Row::has_folder).is_empty();
            return (sending > 0)
                .then(|| words::stop_seeding_question(count, only, sending, folders));
        }
        let (losing, files) = (unfinished.len(), self.with_file(ids).len());
        let is_begun = |row: &&Row| row.torrent().is_some() && row.job.downloaded > 0;
        if unfinished.iter().any(is_begun) {
            return Some(words::remove_torrents_question(count, only, losing, files));
        }
        let on_disk = unfinished.iter().map(|row| row.job.downloaded).sum();
        Some(words::remove_question(count, only, losing, on_disk, files))
    }

    /// What is asked before the files of these finished downloads are
    /// deleted.
    pub(super) fn delete_question(&self, ids: &[JobId]) -> Question {
        let only = match self.those(ids, |_| true)[..] {
            [row] => Some(row.name()),
            _ => None,
        };
        if self.those(ids, Row::has_folder).is_empty() {
            words::delete_question(ids.len(), only.as_deref())
        } else {
            words::delete_folders_question(ids.len(), only.as_deref())
        }
    }

    /// The torrents that send, or are to: seeding can be stopped for good.
    pub(super) fn sending(&self, ids: &[JobId]) -> Vec<JobId> {
        ids_of(&self.those(ids, Row::is_sending))
    }

    /// Those that have stopped sending for good, and can send again.
    pub(super) fn sent(&self, ids: &[JobId]) -> Vec<JobId> {
        ids_of(&self.those(ids, Row::has_sent))
    }

    /// The torrents that still get pieces, whose order can be chosen.
    pub(super) fn with_order(&self, ids: &[JobId]) -> Vec<JobId> {
        let has_order = |row: &Row| {
            let is_known = row.torrent().is_some_and(|t| t.files.is_some());
            is_known && !row.is_done() && !row.waits()
        };
        ids_of(&self.those(ids, has_order))
    }

    /// Whether all of these torrents that still get pieces get them in order.
    pub(super) fn are_in_order(&self, ids: &[JobId]) -> bool {
        let of_order = self.with_order(ids);
        let in_order = |row: &Row| row.torrent().is_some_and(|t| t.is_sequential);
        !of_order.is_empty() && self.those(&of_order, in_order).len() == of_order.len()
    }

    /// Whether the choice that these downloads wait for is one of files.
    pub(super) fn choose_files(&self, ids: &[JobId]) -> bool {
        let waiting = self.those(ids, Row::waits);
        !waiting.is_empty() && waiting.iter().all(|row| row.is_torrent())
    }

    /// Whether what these downloads are found by again are magnet links.
    pub(super) fn have_magnets(&self, ids: &[JobId]) -> bool {
        let rows = self.those(ids, |_| true);
        !rows.is_empty() && rows.iter().all(|row| row.has_magnet())
    }

    /// The links of these downloads, one on a line.
    pub(super) fn links(&self, ids: &[JobId]) -> String {
        let rows = self.those(ids, |_| true);
        let links: Vec<&str> = rows.iter().map(|row| row.job.url.as_str()).collect();
        links.join("\n")
    }

    /// What a report about these downloads needs: for each failed one its
    /// name, its link, the message and the technical text. A report is given
    /// to others, so no link in it has its query or its login.
    pub(super) fn failure_report(&self, ids: &[JobId], around: &Surroundings) -> String {
        let rows = self.those(ids, |_| true);
        let reports: Vec<String> = rows
            .iter()
            .filter_map(|row| {
                let message = row.failure_message(around)?;
                let detail = words::without_secrets(row.failure_detail()?);
                let link = allmedia_log::bare_link(&row.job.url);
                Some(format!("{}\n{link}\n{message}\n{detail}", row.name()))
            })
            .collect();
        reports.join("\n\n")
    }

    /// How many can't be finished without ffmpeg.
    pub(super) fn need_ffmpeg(&self) -> usize {
        let needs = |row: &&Row| row.state() == State::NeedsFfmpeg;
        self.rows.iter().filter(needs).count()
    }

    /// These rows, in the order they are asked for, without those that `keep`
    /// leaves out.
    pub(super) fn those(&self, ids: &[JobId], keep: impl Fn(&Row) -> bool) -> Vec<&Row> {
        // Looked up one by one, a long list that is all selected would take
        // long.
        let places: HashMap<JobId, &Row> = self.rows.iter().map(|row| (row.job.id, row)).collect();
        let rows = ids.iter().filter_map(|id| places.get(id).copied());
        rows.filter(|row| keep(row)).collect()
    }

    /// Whether anything is transferring: the meter shows a speed, not "Idle".
    pub(super) fn is_transferring(&self) -> bool {
        let moves = |r: &Row| r.job.state == JobState::Downloading || r.up_speed() > 0;
        self.rows.iter().any(moves)
    }

    /// Whether "pause all" would do anything.
    pub(super) fn any_can_pause(&self) -> bool {
        self.rows.iter().any(Row::can_pause)
    }

    /// Whether "resume all" would do anything. A failed download is not
    /// resumed with the rest: it is retried on its own.
    pub(super) fn any_can_resume(&self) -> bool {
        self.rows.iter().any(|r| r.state() == State::Paused)
    }

    pub(super) fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for row in &self.rows {
            counts.add(row.state());
        }
        counts
    }

    /// Indices of the rows a filter holds, newest first.
    pub(super) fn visible(&self, filter: Filter) -> Vec<usize> {
        (0..self.rows.len())
            .rev()
            .filter(|&i| filter.matches(self.rows[i].state()))
            .collect()
    }
}
