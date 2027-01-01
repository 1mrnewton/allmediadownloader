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
    JobView, SeedingEnd, Settings, TorrentFacts, TorrentStage, TorrentTrouble,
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
        let ratio = || Some(format!("ratio {:.2}", torrent.ratio()?));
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
            State::Seeding => ratio().into_iter().chain([peers("no peers")]).collect(),
            State::Done | State::Paused if self.is_done() => {
                let sent = (torrent.uploaded > 0).then(ratio).flatten();
                // It stopped by itself, for what the user has set.
                let ended = match torrent.seeding_end {
                    Some(SeedingEnd::Ratio) => Some("ratio limit reached".to_owned()),
                    Some(SeedingEnd::Time) => Some("time limit reached".to_owned()),
                    _ => None,
                };
                sent.into_iter().chain(ended).collect()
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

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use allmedia_core::{Change, FailureKind, JobDetails, Limit};

    use super::{super::needs::tests::only, *};

    fn job(state: JobState) -> JobView {
        JobView {
            id: JobId::new(),
            url: "https://example.com/file.zip".to_owned(),
            name: "file.zip".to_owned(),
            dest: None,
            state,
            total: Some(1000),
            downloaded: 250,
            created_at: 0,
            details: JobDetails::default(),
        }
    }

    /// Read, and waiting for its quality.
    fn waiting() -> JobView {
        let mut job = job(JobState::Paused);
        (job.total, job.downloaded) = (None, 0);
        job.details.awaiting_choice = true;
        job
    }

    fn state_of(state: &JobState) -> State {
        State::of(&job(state.clone()))
    }

    fn failed() -> JobState {
        JobState::Failed {
            reason: "the server said no".to_owned(),
        }
    }

    fn every_state() -> [JobState; 7] {
        [
            JobState::Queued,
            JobState::Probing,
            JobState::Downloading,
            JobState::Paused,
            JobState::Finalizing,
            JobState::Completed,
            failed(),
        ]
    }

    #[test]
    fn a_new_row_has_no_live_numbers() {
        let row = Row::new(job(JobState::Queued));
        assert_eq!((row.speed, row.eta, row.connections), (0, None, 0));
    }

    #[test]
    fn the_fraction_comes_from_the_sizes() {
        let mut row = Row::new(job(JobState::Downloading));
        assert_eq!(row.fraction(), Some(0.25));
        row.job.total = None;
        assert_eq!(row.fraction(), None);
        // An empty file is complete.
        row.job.total = Some(0);
        assert_eq!(row.fraction(), Some(1.0));
    }

    #[test]
    fn all_holds_every_state() {
        for state in every_state() {
            assert!(Filter::All.matches(state_of(&state)), "{state:?}");
        }
    }

    #[test]
    fn every_state_is_in_exactly_one_filter_below_all() {
        for state in every_state() {
            let holders = Filter::EVERY
                .iter()
                .filter(|f| **f != Filter::All && f.matches(state_of(&state)))
                .count();
            assert_eq!(holders, 1, "{state:?}");
        }
    }

    #[test]
    fn waiting_and_working_states_are_active() {
        for state in [
            JobState::Queued,
            JobState::Probing,
            JobState::Downloading,
            JobState::Finalizing,
        ] {
            assert!(Filter::Active.matches(state_of(&state)), "{state:?}");
        }
        assert!(Filter::Paused.matches(State::Paused));
        assert!(Filter::Done.matches(State::Done));
        assert!(Filter::NeedsAttention.matches(State::Failed));
    }

    #[test]
    fn filters_are_named_as_the_sidebar_names_them() {
        let labels = Filter::EVERY.map(Filter::label);
        assert_eq!(
            labels,
            ["All", "Active", "Paused", "Done", "Needs attention"]
        );
    }

    fn progress(id: JobId, downloaded: u64) -> CoreEvent {
        CoreEvent::Progress(vec![JobProgress {
            id,
            downloaded,
            total: Some(1000),
            speed: 300,
            connections: 4,
            eta_secs: Some(2),
            ranges: None,
        }])
    }

    #[test]
    fn before_the_list_arrives_nothing_is_said_about_it() {
        let mut list = Downloads::default();
        for filter in Filter::EVERY {
            assert_eq!(list.area(filter), Area::Blank, "{filter:?}");
            assert_eq!(list.counts().of(filter), 0);
        }
        // Nor is the meter "Idle".
        assert!(!list.is_known());
        // News about a download is not the list: it would show as the only
        // one there is.
        assert!(!list.apply(CoreEvent::Added(job(JobState::Queued))));
        assert_eq!(list.area(Filter::All), Area::Blank);
        assert_eq!(list.counts(), Counts::default());

        list.reset(Vec::new());
        assert!(list.is_known());
        for filter in Filter::EVERY {
            assert_eq!(list.area(filter), Area::NoDownloads, "{filter:?}");
        }
        assert!(list.apply(CoreEvent::Added(job(JobState::Queued))));
        assert_eq!(list.area(Filter::All), Area::Rows);
    }

    #[test]
    fn the_list_area_follows_the_filter() {
        let mut list = Downloads::default();
        list.reset(vec![job(JobState::Paused), job(JobState::Completed)]);
        for filter in [Filter::All, Filter::Paused, Filter::Done] {
            assert_eq!(list.area(filter), Area::Rows, "{filter:?}");
        }
        for filter in [Filter::Active, Filter::NeedsAttention] {
            let line = filter.empty_text().expect("a line");
            assert_eq!(list.area(filter), Area::EmptyFilter(line));
        }
    }

    #[test]
    fn a_list_that_cannot_be_read_is_not_an_empty_one() {
        let mut list = Downloads::default();
        list.set_unreadable();
        for filter in Filter::EVERY {
            assert_eq!(list.area(filter), Area::Unreadable, "{filter:?}");
        }
        assert!(!list.is_known());
        // Rows from before go: they may not be true any more.
        list.reset(vec![job(JobState::Downloading)]);
        list.set_unreadable();
        assert!(list.rows().is_empty());
        assert_eq!(list.counts(), Counts::default());
        // A list that arrives after all is shown.
        list.reset(vec![job(JobState::Downloading)]);
        assert_eq!(list.area(Filter::All), Area::Rows);
    }

    #[test]
    fn added_twice_updates_and_does_not_duplicate() {
        let mut list = Downloads::default();
        list.reset(Vec::new());
        let first = job(JobState::Queued);
        assert!(list.apply(CoreEvent::Added(first.clone())));
        assert!(list.apply(CoreEvent::Added(JobView {
            state: JobState::Probing,
            ..first.clone()
        })));
        assert_eq!(list.rows().len(), 1);
        assert_eq!(list.rows()[0].job.state, JobState::Probing);
    }

    #[test]
    fn progress_sets_the_live_numbers() {
        let mut list = Downloads::default();
        let j = job(JobState::Downloading);
        list.reset(vec![j.clone()]);
        assert!(list.apply(progress(j.id, 600)));
        let row = &list.rows()[0];
        assert_eq!(row.job.downloaded, 600);
        assert_eq!((row.speed, row.eta, row.connections), (300, Some(2), 4));
        assert_eq!(list.total_speed(), 300);
    }

    #[test]
    fn progress_for_an_unknown_download_is_ignored() {
        let mut list = Downloads::default();
        list.reset(vec![job(JobState::Downloading)]);
        list.apply(progress(JobId::new(), 600));
        assert_eq!(list.rows()[0].job.downloaded, 250);
    }

    #[test]
    fn a_change_while_active_does_not_lower_the_progress() {
        let mut list = Downloads::default();
        let j = job(JobState::Downloading);
        list.reset(vec![j.clone()]);
        list.apply(progress(j.id, 600));
        // The saved figure (250) lags the live one (600).
        list.apply(CoreEvent::Changed(j.clone()));
        assert_eq!(list.rows()[0].job.downloaded, 600);
        assert_eq!(list.rows()[0].speed, 300);
    }

    #[test]
    fn a_change_to_a_resting_state_clears_the_live_numbers() {
        let mut list = Downloads::default();
        let j = job(JobState::Downloading);
        list.reset(vec![j.clone()]);
        list.apply(progress(j.id, 600));
        list.apply(CoreEvent::Changed(JobView {
            state: JobState::Paused,
            downloaded: 580,
            ..j
        }));
        let row = &list.rows()[0];
        // At rest the saved figure is the truth.
        assert_eq!(row.job.downloaded, 580);
        assert_eq!((row.speed, row.eta, row.connections), (0, None, 0));
    }

    #[test]
    fn a_change_to_finishing_clears_the_live_numbers() {
        let mut list = Downloads::default();
        let j = job(JobState::Downloading);
        list.reset(vec![j.clone()]);
        list.apply(progress(j.id, 1000));
        assert_eq!(list.total_speed(), 300);
        for state in [JobState::Finalizing, JobState::Probing] {
            list.apply(progress(j.id, 1000));
            list.apply(CoreEvent::Changed(JobView {
                state: state.clone(),
                downloaded: 990,
                ..j.clone()
            }));
            let row = &list.rows()[0];
            assert_eq!(
                (row.speed, row.eta, row.connections),
                (0, None, 0),
                "{state:?}"
            );
            // Still at work, so the live figure is not taken back.
            assert_eq!(row.job.downloaded, 1000, "{state:?}");
            // Nothing transfers: the meter says "Idle" and draws no speed.
            assert!(!list.is_transferring());
            assert_eq!(list.total_speed(), 0);
        }
    }

    #[test]
    fn a_change_that_keeps_downloading_keeps_the_live_numbers() {
        let mut list = Downloads::default();
        let j = job(JobState::Downloading);
        list.reset(vec![j.clone()]);
        list.apply(progress(j.id, 600));
        list.apply(CoreEvent::Changed(JobView {
            name: "renamed.zip".to_owned(),
            ..j
        }));
        let row = &list.rows()[0];
        assert_eq!((row.speed, row.eta, row.connections), (300, Some(2), 4));
    }

    #[test]
    fn a_late_speed_for_a_stopped_download_is_not_counted() {
        let mut list = Downloads::default();
        let j = job(JobState::Paused);
        list.reset(vec![j.clone()]);
        // The last progress report of a transfer can arrive after its pause.
        list.apply(progress(j.id, 600));
        assert_eq!(list.total_speed(), 0);
    }

    #[test]
    fn removed_takes_the_row_away() {
        let mut list = Downloads::default();
        let (a, b) = (job(JobState::Paused), job(JobState::Completed));
        list.reset(vec![a.clone(), b.clone()]);
        assert!(list.apply(CoreEvent::Removed(a.id)));
        assert_eq!(list.position(a.id), None);
        assert_eq!(list.position(b.id), Some(0));
    }

    #[test]
    fn visible_rows_are_newest_first_and_filtered() {
        let mut list = Downloads::default();
        list.reset(vec![
            job(JobState::Completed),
            job(JobState::Downloading),
            job(JobState::Completed),
        ]);
        assert_eq!(list.visible(Filter::All), [2, 1, 0]);
        assert_eq!(list.visible(Filter::Done), [2, 0]);
        assert_eq!(list.visible(Filter::Active), [1]);
        assert!(list.visible(Filter::Paused).is_empty());
    }

    #[test]
    fn states_use_the_fixed_words() {
        let words: Vec<&str> = every_state()
            .iter()
            .map(|state| state_of(state).word())
            .collect();
        assert_eq!(
            words,
            [
                "Queued",
                "Finding media",
                "Downloading",
                "Paused",
                "Finishing",
                "Done",
                "Failed"
            ]
        );
    }

    #[test]
    fn every_state_has_a_mark_and_only_working_states_turn() {
        let marks: Vec<&str> = every_state()
            .iter()
            .map(|state| state_of(state).mark())
            .collect();
        assert_eq!(
            marks,
            [
                "mark-queued",
                "mark-spinner",
                "mark-down",
                "mark-paused",
                "mark-spinner",
                "mark-done",
                "mark-failed"
            ]
        );
        for state in every_state() {
            let state = state_of(&state);
            assert_eq!(state.is_busy(), state.mark() == "mark-spinner");
        }
    }

    #[test]
    fn colour_means_moving_done_or_failed() {
        use State::*;
        for moving in [FindingMedia, Downloading, Finishing] {
            assert_eq!(moving.tone(), Tone::Downloading);
        }
        // A pause is the user's own choice and a queue needs nothing.
        assert_eq!(Paused.tone(), Tone::Paused);
        assert_eq!(Queued.tone(), Tone::Queued);
        assert_eq!(Done.tone(), Tone::Done);
        assert_eq!(Failed.tone(), Tone::Failed);
    }

    /// The four states that a download is in for what is around it.
    fn waiting_for() -> [JobView; 4] {
        let of = |state, learn: fn(&mut JobDetails)| {
            let mut job = job(state);
            (job.downloaded, job.total) = (250, Some(1000));
            learn(&mut job.details);
            job
        };
        [
            of(JobState::Queued, |details| details.scheduled = true),
            of(failed(), |details| {
                details.failure = Some(FailureKind::NeedsFfmpeg);
            }),
            of(failed(), |details| {
                details.failure = Some(FailureKind::Network);
                details.waits_for_network = true;
            }),
            of(failed(), |details| {
                details.failure = Some(FailureKind::Disk);
                details.facts.disk = Some(DiskProblem::Full { room: None });
            }),
        ]
    }

    #[test]
    fn what_a_download_waits_for_has_its_word_and_keeps_what_is_on_disk() {
        use State::{DiskFull, NeedsFfmpeg, NoNetwork, Scheduled};
        let attention = (Filter::NeedsAttention, "mark-warning", Tone::Warning);
        let table = [
            (
                Scheduled,
                "Scheduled",
                (Filter::Paused, "mark-queued", Tone::Paused),
                Action::StartNow,
            ),
            (NeedsFfmpeg, "Needs ffmpeg", attention, Action::Settings),
            (NoNetwork, "No network", attention, Action::Retry),
            (DiskFull, "Disk full", attention, Action::Retry),
        ];
        for (job, (state, word, look, action)) in waiting_for().into_iter().zip(table) {
            let mut row = Row::new(job);
            assert_eq!((row.state(), row.state().word()), (state, word));
            let filter = Filter::of(state);
            assert_eq!((filter, state.mark(), state.tone()), look, "{word}");
            assert_eq!(row.action(), Some(action), "{word}");
            // The buttons of a row at rest, or one that is always there.
            assert_eq!(row.is_more_last(), state == Scheduled, "{word}");
            assert!(matches!(row.bar(), Bar::Range { moving: false, .. }));
            assert_eq!(row.progress_text().0.as_deref(), Some("25%"), "{word}");
            assert_eq!(row.rate_text(Day::today()), (None, None), "{word}");
            row.job.downloaded = 0;
            assert_eq!(row.bar(), Bar::Empty, "{word}");
        }
    }

    #[test]
    fn a_scheduled_download_says_when_it_starts() {
        let [mut job, ..] = waiting_for();
        job.url = "https://example.com/film.mp4".to_owned();
        // Nobody knows when: the table has no time.
        assert_eq!(Row::new(job.clone()).facts(), ["example.com"]);
        let soon = now() + 3_600_000;
        job.details.starts_at = Some(soon);
        let time = format::starts(soon, now()).unwrap();
        let facts = Row::new(job).facts();
        assert_eq!(facts, [format!("starts {time}"), "example.com".to_owned()]);
    }

    #[test]
    fn a_download_that_waits_for_the_network_has_not_failed_for_good() {
        let [scheduled, joins, offline, full] = waiting_for();
        let mut list = Downloads::default();
        list.reset(vec![scheduled.clone()]);
        // The log has a line for the others, once each.
        for job in [&joins, &full] {
            assert!(list.newly_failed(&CoreEvent::Added(job.clone())).is_some());
        }
        let event = CoreEvent::Added(offline.clone());
        assert_eq!(list.newly_failed(&event), None);
        list.apply(event);
        assert_eq!(list.counts().failed, 0);
        // The server is there again, and says no.
        let mut gone = offline;
        gone.details.waits_for_network = false;
        let event = CoreEvent::Changed(gone);
        assert!(list.newly_failed(&event).is_some());
        list.apply(event.clone());
        assert_eq!(list.newly_failed(&event), None);
        assert_eq!(list.counts().failed, 1);
    }

    #[test]
    fn what_waits_for_the_network_is_paused_with_others_and_retried_alone() {
        let [scheduled, joins, offline, full] = waiting_for();
        let running = job(JobState::Downloading);
        let [plan, join, net, disk, run] =
            [&scheduled, &joins, &offline, &full, &running].map(|job| job.id);
        let mut list = Downloads::default();
        list.reset(vec![scheduled, joins, offline.clone(), full, running]);
        assert!(list.pausable(&[net]).is_empty());
        assert!(matches!(list.toggle(&[net]), Some(Toggle::Resume(ids)) if ids == [net]));
        let mut both = list.pausable(&[net, run]);
        both.sort_unstable();
        let mut wanted = [net, run];
        wanted.sort_unstable();
        assert_eq!(both, wanted);
        // The other two stand still as it is.
        assert_eq!(list.pausable(&[join, disk, run]), [run]);
        for id in [join, net, disk] {
            assert_eq!(list.failed(&[id]), [id]);
        }
        assert_eq!(list.queued(&[plan, join, net, disk]), [plan]);
        // It alone is a reason for "Pause all": it would go on by itself.
        list.reset(vec![offline]);
        assert!(list.any_can_pause());
    }

    #[test]
    fn counts_agree_with_the_filters() {
        let mut list = Downloads::default();
        assert_eq!(list.counts(), Counts::default());
        let mut jobs: Vec<JobView> = every_state().into_iter().map(job).collect();
        jobs.push(job(JobState::Completed));
        jobs.push(job(failed()));
        jobs.push(job(failed()));
        list.reset(jobs);
        let counts = list.counts();
        assert_eq!(
            counts,
            Counts {
                all: 10,
                active: 4,
                paused: 1,
                done: 2,
                attention: 3,
                failed: 3,
            }
        );
        for filter in Filter::EVERY {
            assert_eq!(counts.of(filter), list.visible(filter).len(), "{filter:?}");
        }
    }

    fn row(state: JobState, downloaded: u64, total: Option<u64>) -> Row {
        Row::new(JobView {
            downloaded,
            total,
            ..job(state)
        })
    }

    const MB: u64 = 1024 * 1024;

    /// Ranges of a file by their first byte and the first that is missing.
    fn on_disk(ranges: &[(u64, u64)], is_writing: bool) -> Arc<[JobRange]> {
        let range = |&(start, end): &(u64, u64)| JobRange {
            start,
            end,
            is_writing,
        };
        ranges.iter().map(range).collect()
    }

    #[test]
    fn a_transfer_of_which_only_a_figure_is_known_draws_one_range() {
        let bar = |connections| {
            let mut row = row(JobState::Downloading, 250, Some(1000));
            row.connections = connections;
            row.bar()
        };
        let range = |head| Bar::Range {
            fraction: 0.25,
            moving: true,
            head,
        };
        assert_eq!(bar(1), range(true));
        // Nobody writes before the server has answered.
        assert_eq!(bar(0), range(false));
    }

    #[test]
    fn the_bar_has_the_ranges_the_core_tells() {
        let told = |downloaded, connections, ranges| JobProgress {
            id: JobId::new(),
            downloaded,
            total: Some(1000),
            speed: 0,
            connections,
            eta_secs: None,
            ranges,
        };
        let running = job(JobState::Downloading);
        let mut d = Downloads::default();
        d.reset(vec![running.clone()]);
        let mut hear = |progress| {
            let id = running.id;
            d.apply(CoreEvent::Progress(vec![JobProgress { id, ..progress }]));
            d.rows()[0].bar()
        };
        let bar = |ranges, moving| Bar::Ranges {
            ranges,
            total: 1000,
            moving,
        };
        let some = on_disk(&[(0, 100), (500, 650)], true);
        assert_eq!(
            hear(told(250, 2, Some(some.clone()))),
            bar(some.clone(), true)
        );
        // It goes on, and the server is still to answer: what was on disk is.
        assert_eq!(hear(told(0, 0, None)), bar(some.clone(), true));
        assert_eq!(d.rows()[0].job.downloaded, 250);

        // At rest it is what the core has saved.
        let saved = on_disk(&[(0, 100), (500, 640)], false);
        let mut paused = running.clone();
        (paused.state, paused.downloaded) = (JobState::Paused, 240);
        (paused.total, paused.details.ranges) = (Some(1000), Some(saved.clone()));
        d.apply(CoreEvent::Changed(paused.clone()));
        assert_eq!(d.rows()[0].bar(), bar(saved.clone(), false));

        // While it runs, what was saved lags what was told.
        for (at, shown) in [(200, &some), (400, &saved)] {
            let mut d = Downloads::default();
            d.reset(vec![running.clone()]);
            let id = running.id;
            let progress = told(250, 2, Some(some.clone()));
            d.apply(CoreEvent::Progress(vec![JobProgress { id, ..progress }]));
            let mut changed = paused.clone();
            (changed.state, changed.downloaded) = (JobState::Downloading, at);
            d.apply(CoreEvent::Changed(changed));
            assert_eq!(d.rows()[0].bar(), bar(shown.clone(), true), "{at}");
        }

        // A list that says nothing of what is on disk is no list.
        paused.details.ranges = Some(on_disk(&[], false));
        d.apply(CoreEvent::Changed(paused));
        let one = Bar::Range {
            fraction: 0.24,
            moving: false,
            head: false,
        };
        assert_eq!(d.rows()[0].bar(), one);
    }

    /// The log of the only download, with a mark at what is an error.
    fn log_of(d: &Downloads) -> Vec<String> {
        let lines = d.rows()[0].history.log();
        let text = |line: &crate::details::LogLine| match line.is_error {
            true => format!("! {}", line.text),
            false => line.text.to_string(),
        };
        lines.map(text).collect()
    }

    #[test]
    fn the_log_says_what_happened_while_the_window_was_there() {
        let mut d = Downloads::default();
        d.reset(Vec::new());
        let mut job = job(JobState::Queued);
        job.url = "https://bob:hunter2@files.test/b.zip?token=tok3n".to_owned();
        job.downloaded = 0;
        d.apply(CoreEvent::Added(job.clone()));
        let mut change = |state, downloaded| {
            job.state = state;
            (job.downloaded, job.total) = (downloaded, Some(1000));
            d.apply(CoreEvent::Changed(job.clone()));
            log_of(&d).last().cloned().unwrap()
        };
        assert_eq!(change(JobState::Probing, 0), "Finding media.");
        assert_eq!(change(JobState::Downloading, 0), "Downloading.");
        // It is the same state: nothing happened.
        assert_eq!(change(JobState::Downloading, 400), "Downloading.");
        let paused = "Paused. 400 B of 1000 B on disk.";
        assert_eq!(change(JobState::Paused, 400), paused);
        let reason = "GET https://bob:hunter2@files.test/b.zip?token=tok3n: 403".to_owned();
        let failed = JobState::Failed { reason };
        let why = "! Failed: GET https://files.test/b.zip: 403";
        assert_eq!(change(failed, 400), why);
        let begins = ["Added https://files.test/b.zip", "Queued."];
        assert_eq!(log_of(&d)[..2], begins);
        assert_eq!(log_of(&d).len(), 6);

        // The window was too far behind, and reads the list again.
        let log = log_of(&d);
        d.reset(vec![job.clone()]);
        assert_eq!(log_of(&d), log);
        job.state = JobState::Queued;
        d.reset(vec![job.clone()]);
        assert_eq!(log_of(&d).len(), log.len() + 1);
        // What was removed and added again is another download.
        d.apply(CoreEvent::Removed(job.id));
        d.apply(CoreEvent::Added(job));
        assert_eq!(log_of(&d), begins);
    }

    #[test]
    fn the_log_of_an_earlier_failure_says_why() {
        let mut d = Downloads::default();
        d.reset(vec![job(failed())]);
        let lines: Vec<_> = d.rows()[0].history.log().collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].is_error && lines[0].at.is_none());
        assert!(lines[0].text.starts_with("Failed: "), "{}", lines[0].text);
        // Of any other nothing is known.
        d = Downloads::default();
        d.reset(vec![job(JobState::Paused)]);
        assert_eq!(d.rows()[0].history.log().count(), 0);
    }

    #[test]
    fn the_seconds_are_noted_of_what_transfers_and_go_with_the_row() {
        let (running, paused) = (job(JobState::Downloading), job(JobState::Paused));
        let mut d = Downloads::default();
        d.reset(vec![running.clone(), paused]);
        d.apply(progress(running.id, 600));
        d.second(Instant::now(), 5000);
        let samples = |d: &Downloads, ix: usize| d.rows()[ix].history.speeds().samples().len();
        assert_eq!((samples(&d, 0), samples(&d, 1)), (1, 0));
        assert_eq!(d.rows()[0].history.speeds().samples()[0].down, 300);
        d.apply(CoreEvent::Removed(running.id));
        d.apply(CoreEvent::Added(running));
        assert_eq!(samples(&d, 1), 0);
    }

    #[test]
    fn work_without_a_number_is_indeterminate() {
        assert_eq!(row(JobState::Probing, 0, None).bar(), Bar::Indeterminate);
        assert_eq!(
            row(JobState::Downloading, 4096, None).bar(),
            Bar::Indeterminate
        );
    }

    #[test]
    fn a_resting_bar_has_no_head() {
        for state in [JobState::Paused, JobState::Queued] {
            assert_eq!(
                row(state.clone(), 340, Some(1000)).bar(),
                Bar::Range {
                    fraction: 0.34,
                    moving: false,
                    head: false
                },
                "{state:?}"
            );
            // Nothing on disk yet: the track alone.
            assert_eq!(row(state.clone(), 0, Some(1000)).bar(), Bar::Empty);
            assert_eq!(row(state, 0, None).bar(), Bar::Empty);
        }
    }

    #[test]
    fn finishing_is_full_and_records_have_no_bar() {
        assert_eq!(
            row(JobState::Finalizing, 990, Some(1000)).bar(),
            Bar::Range {
                fraction: 1.0,
                moving: true,
                head: false
            }
        );
        assert_eq!(row(JobState::Completed, 1000, Some(1000)).bar(), Bar::None);
        assert_eq!(row(failed(), 10, Some(1000)).bar(), Bar::None);
    }

    fn changed(job: &JobView, state: JobState) -> CoreEvent {
        CoreEvent::Changed(JobView {
            state,
            downloaded: 1000,
            ..job.clone()
        })
    }

    #[test]
    fn a_download_that_completes_shows_the_completion_step_once() {
        let mut list = Downloads::default();
        let j = job(JobState::Downloading);
        list.reset(vec![j.clone()]);
        let done = changed(&j, JobState::Completed);
        assert_eq!(list.newly_done(&done), Some(j.id));
        list.apply(done.clone());
        assert_eq!(list.rows()[0].bar(), Bar::Completed);
        // The same news again neither restarts the step nor ends it.
        assert_eq!(list.newly_done(&done), None);
        list.apply(done.clone());
        assert_eq!(list.rows()[0].bar(), Bar::Completed);
        // The view ends it after the hold and the fade: a record has no bar.
        assert!(list.end_completion(j.id));
        assert_eq!(list.rows()[0].bar(), Bar::None);
        assert!(!list.end_completion(j.id));
        list.apply(done);
        assert_eq!(list.rows()[0].bar(), Bar::None);
    }

    #[test]
    fn finishing_then_done_completes_too() {
        let mut list = Downloads::default();
        let j = job(JobState::Downloading);
        list.reset(vec![j.clone()]);
        let finishing = changed(&j, JobState::Finalizing);
        assert_eq!(list.newly_done(&finishing), None);
        list.apply(finishing);
        assert!(!list.rows()[0].completing);
        let done = changed(&j, JobState::Completed);
        assert_eq!(list.newly_done(&done), Some(j.id));
        list.apply(done);
        assert_eq!(list.rows()[0].bar(), Bar::Completed);
    }

    #[test]
    fn a_download_found_done_is_a_record_from_the_start() {
        let mut list = Downloads::default();
        let j = job(JobState::Completed);
        list.reset(vec![j.clone()]);
        assert_eq!(list.rows()[0].bar(), Bar::None);
        assert_eq!(list.newly_done(&changed(&j, JobState::Completed)), None);
        // Nor does one the window first hears of when it is already done.
        let other = job(JobState::Completed);
        assert_eq!(list.newly_done(&CoreEvent::Added(other.clone())), None);
        list.apply(CoreEvent::Added(other));
        assert_eq!(list.rows()[1].bar(), Bar::None);
        // A download the list does not hold completes nothing.
        let unknown = job(JobState::Downloading);
        assert_eq!(
            list.newly_done(&changed(&unknown, JobState::Completed)),
            None
        );
        assert!(!list.end_completion(unknown.id));
    }

    #[test]
    fn a_download_started_again_stops_completing() {
        let mut list = Downloads::default();
        let j = job(JobState::Downloading);
        list.reset(vec![j.clone()]);
        list.apply(changed(&j, JobState::Completed));
        list.apply(changed(&j, JobState::Queued));
        assert!(!list.rows()[0].completing);
        assert_ne!(list.rows()[0].bar(), Bar::Completed);
    }

    #[test]
    fn connections_are_a_fact_only_above_one() {
        let mut r = row(JobState::Downloading, 250, Some(1000));
        assert_eq!(r.facts(), ["example.com"]);
        r.connections = 1;
        assert_eq!(r.facts(), ["example.com"]);
        r.connections = 8;
        assert_eq!(r.facts(), ["example.com", "8 connections"]);
        // Only while transferring, and only with a size to split.
        r.job.total = None;
        assert_eq!(r.facts(), ["example.com"]);
        r.job.total = Some(1000);
        r.job.state = JobState::Paused;
        assert_eq!(r.facts(), ["example.com"]);
    }

    #[test]
    fn a_queued_row_says_its_place_in_the_queue_first() {
        let mut r = row(JobState::Queued, 0, None);
        r.job.details.queue_position = Some(2);
        // The format waits until there is a transfer it says something about.
        r.job.details.format = Some("1080p mp4".to_owned());
        assert_eq!(r.facts(), ["2nd in queue", "example.com"]);
        r.job.details.queue_position = Some(1);
        assert_eq!(r.facts(), ["1st in queue", "example.com"]);
        // The place is only told while there is one.
        for state in every_state() {
            if state != JobState::Queued {
                r.job.state = state;
                assert!(!r.facts().iter().any(|fact| fact.contains("queue")));
            }
        }
    }

    #[test]
    fn a_media_row_names_the_chosen_format() {
        let mut r = row(JobState::Downloading, 250, Some(1000));
        r.connections = 8;
        r.job.details.format = Some("1080p mp4".to_owned());
        assert_eq!(r.facts(), ["example.com", "1080p MP4", "8 connections"]);
        r.job.total = None;
        assert_eq!(r.facts(), ["example.com"]);
        r.job.state = JobState::Paused;
        assert_eq!(r.facts(), ["example.com"]);
        r.job.state = JobState::Completed;
        assert_eq!(r.facts(), ["example.com", "1080p MP4"]);
        r.job.details.format = Some("audio m4a".to_owned());
        assert_eq!(r.facts(), ["example.com", "audio M4A"]);
        // A plain file has none.
        r.job.details.format = None;
        assert_eq!(r.facts(), ["example.com"]);
    }

    #[test]
    fn the_host_is_the_one_the_core_names() {
        let mut r = row(JobState::Paused, 0, None);
        r.job.details.host = Some("media.example.org".to_owned());
        assert_eq!(r.facts(), ["media.example.org"]);
        r.job.state = failed();
        r.job.details.failure = Some(FailureKind::RateLimited);
        let message = r.failure_message(&only("Downloads")).unwrap();
        assert!(message.contains("media.example.org"), "{message}");
    }

    #[test]
    fn the_source_host_is_a_fact_of_the_states_that_name_it() {
        for state in [
            JobState::Queued,
            JobState::Probing,
            JobState::Downloading,
            JobState::Paused,
            JobState::Completed,
        ] {
            let mut r = row(state.clone(), 0, None);
            r.job.url = "https://www.media.example.org:8080/v/1?t=2".to_owned();
            assert_eq!(r.facts(), ["media.example.org"], "{state:?}");
            // A link without a host leaves the fact out.
            r.job.url = "magnet:?xt=urn:btih:abc".to_owned();
            assert!(r.facts().is_empty(), "{state:?}");
        }
        assert!(row(JobState::Finalizing, 0, None).facts().is_empty());
    }

    #[test]
    fn a_failed_row_says_the_message_and_keeps_the_detail_apart() {
        let r = row(failed(), 10, Some(1000));
        assert!(r.facts().is_empty());
        assert_eq!(
            r.failure_message(&only("~")).as_deref(),
            Some(failures::UNKNOWN)
        );
        assert_eq!(r.failure_detail(), Some("the server said no"));
        let paused = row(JobState::Paused, 0, None);
        assert_eq!(paused.failure_detail(), None);
        assert_eq!(paused.failure_message(&only("~")), None);
        // With a kind the message is about it, and names the link's host.
        let mut r = row(failed(), 10, Some(1000));
        r.job.url = "https://bob:hunter2@www.example.com/f?token=tok3n".to_owned();
        r.job.details.failure = Some(FailureKind::Network);
        assert_eq!(
            r.failure_message(&only("~")).as_deref(),
            Some("Can’t reach example.com. Check the connection, then retry.")
        );
    }

    #[test]
    fn every_byte_in_is_99_percent_until_the_download_finishes() {
        let text = |state| row(state, 86 * MB, Some(86 * MB)).progress_text();
        let some = |s: &str| Some(s.to_owned());
        // All bytes have arrived and the file is not closed or moved yet.
        assert_eq!(
            text(JobState::Downloading),
            (some("99%"), some("86.0 MB of 86.0 MB"))
        );
        assert_eq!(
            text(JobState::Paused),
            (some("99%"), some("86.0 MB of 86.0 MB"))
        );
        assert_eq!(
            text(JobState::Queued),
            (some("99%"), some("86.0 MB of 86.0 MB"))
        );
        // The core says it is finishing: now it is 100%.
        assert_eq!(text(JobState::Finalizing), (some("100%"), some("86.0 MB")));
        // An empty file is the same.
        assert_eq!(
            row(JobState::Downloading, 0, Some(0)).progress_text().0,
            some("99%")
        );
    }

    #[test]
    fn progress_text_follows_the_state() {
        let text = |state, done, total| row(state, done, total).progress_text();
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            text(JobState::Downloading, 584 * MB, Some(1454 * MB)),
            (some("40%"), some("584 MB of 1.42 GB"))
        );
        assert_eq!(
            text(JobState::Paused, 412 * MB, Some(1239 * MB)),
            (some("33%"), some("412 MB of 1.21 GB"))
        );
        assert_eq!(
            text(JobState::Queued, 0, Some(10 * MB)),
            (some("0%"), some("0 B of 10.0 MB"))
        );
        // Size unknown: the bytes so far.
        for state in [JobState::Downloading, JobState::Paused, JobState::Queued] {
            assert_eq!(text(state, 3 * MB, None), (None, some("3.00 MB")));
        }
        assert_eq!(
            text(JobState::Finalizing, MB, None),
            (None, some("1.00 MB"))
        );
        assert_eq!(text(JobState::Completed, MB, None), (None, some("1.00 MB")));
        // Nothing yet of an unknown size: never an empty line under a bar.
        assert_eq!(text(JobState::Queued, 0, None), (some("0%"), None));
        assert_eq!(text(JobState::Paused, 0, None), (some("0%"), None));
        assert_eq!(text(JobState::Downloading, 0, None), (None, some("0 B")));
        assert_eq!(
            text(JobState::Finalizing, 86 * MB, Some(86 * MB)),
            (some("100%"), some("86.0 MB"))
        );
        // A record shows its size and nothing else.
        assert_eq!(
            text(JobState::Completed, 212 * MB, Some(212 * MB)),
            (None, some("212 MB"))
        );
        assert_eq!(text(JobState::Probing, 0, None), (None, None));
        assert_eq!(text(failed(), 5 * MB, Some(9 * MB)), (None, None));
    }

    #[test]
    fn only_a_transfer_has_a_rate() {
        let today = Day::today();
        let mut r = row(JobState::Downloading, 250, Some(1000));
        // The speed is always written, so the column does not blink.
        assert_eq!(r.rate_text(today), (Some("0 B/s".to_owned()), None));
        r.speed = 3 * MB;
        r.eta = Some(292);
        assert_eq!(
            r.rate_text(today),
            (Some("3.00 MB/s".to_owned()), Some("4m 52s left".to_owned()))
        );
        for state in every_state() {
            if state != JobState::Downloading {
                r.job.state = state;
                assert_eq!(r.rate_text(today), (None, None));
            }
        }
    }

    #[test]
    fn a_done_row_says_when_it_finished() {
        let today = Day::today();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let now = i64::try_from(now.as_millis()).unwrap();
        let mut r = row(JobState::Completed, 1000, Some(1000));
        r.job.details.completed_at = Some(now);
        let (speed, time) = r.rate_text(today);
        assert_eq!(speed, None);
        let time = time.unwrap();
        assert_eq!(Some(&time), format::when(now, today.unwrap()).as_ref());
        // Long ago it is a date.
        r.job.details.completed_at = Some(1_765_540_800_000);
        let time = r.rate_text(today).1.unwrap();
        assert!(time.ends_with(" Dec 2025"), "{time}");

        // Nothing is made up: no time, or no calendar to tell it by.
        assert_eq!(r.rate_text(None), (None, None));
        r.job.details.completed_at = None;
        assert_eq!(r.rate_text(today), (None, None));
        // A time left over from before says nothing of another state.
        r.job.details.completed_at = Some(now);
        for state in every_state() {
            if state != JobState::Completed {
                r.job.state = state;
                assert_ne!(r.rate_text(today).1.as_deref(), Some(time.as_str()));
            }
        }
    }

    #[test]
    fn the_first_action_fits_the_state() {
        let action = |state| row(state, 0, None).action();
        assert_eq!(action(JobState::Queued), Some(Action::StartNow));
        assert_eq!(action(JobState::Probing), Some(Action::Cancel));
        assert_eq!(action(JobState::Downloading), Some(Action::Pause));
        assert_eq!(action(JobState::Paused), Some(Action::Resume));
        assert_eq!(action(JobState::Finalizing), None);
        assert_eq!(action(JobState::Completed), Some(Action::Reveal));
        assert_eq!(action(failed()), Some(Action::Retry));
    }

    #[test]
    fn finding_media_offers_pause_as_soon_as_there_is_data_on_disk() {
        let action = |downloaded| row(JobState::Probing, downloaded, None).action();
        assert_eq!(action(0), Some(Action::Cancel));
        assert_eq!(action(1), Some(Action::Pause));
        assert_eq!(action(12_000_000), Some(Action::Pause));
    }

    #[test]
    fn a_retried_download_with_data_on_disk_is_paused_and_never_cancelled() {
        let mut list = Downloads::default();
        let failed = job(failed());
        let id = failed.id;
        list.reset(vec![failed.clone()]);
        let mut change = |state| {
            let job = JobView {
                state,
                ..failed.clone()
            };
            list.apply(CoreEvent::Changed(job));
            let row = list.get(id).expect("the row");
            row.action()
        };
        // The button before Pause takes nothing away, and Pause keeps its
        // place from then on: a press meant for it never lands on Cancel.
        assert_eq!(change(JobState::Queued), Some(Action::StartNow));
        for state in [JobState::Probing, JobState::Downloading] {
            assert_eq!(change(state.clone()), Some(Action::Pause), "{state:?}");
        }
        // It fails again: what is on disk is still there to go on from.
        assert_eq!(change(failed.state.clone()), Some(Action::Retry));
    }

    #[test]
    fn only_the_search_for_media_offers_cancel() {
        for state in every_state() {
            for done in [0, 250] {
                let row = row(state.clone(), done, Some(1000));
                let is_cancel = state == JobState::Probing && done == 0;
                assert_eq!(row.has_cancel(), is_cancel, "{state:?} with {done}");
            }
        }
    }

    #[test]
    fn a_row_knows_when_it_changed_and_when_remove_changed_its_place() {
        let mut list = Downloads::default();
        let download = job(failed());
        list.reset(vec![download.clone()]);
        let row = &list.rows()[0];
        assert_eq!((row.changed, row.remove_moved), (None, None));
        let mut change = |state| {
            let before = Instant::now();
            list.apply(changed(&download, state));
            let row = &list.rows()[0];
            let is_new = |at: Option<Instant>| at.is_some_and(|at| at >= before);
            (is_new(row.changed), is_new(row.remove_moved))
        };
        // Tried again: Remove goes to the end, where Retry was, and stays.
        assert_eq!(change(JobState::Queued), (true, true));
        assert_eq!(change(JobState::Probing), (true, false));
        assert_eq!(change(JobState::Downloading), (true, false));
        assert_eq!(change(JobState::Downloading), (false, false));
        // A failure brings Retry back.
        assert_eq!(change(failed()), (true, true));
        assert_eq!(change(failed()), (false, false));
    }

    #[test]
    fn a_row_that_gets_another_place_knows_when() {
        let start = Instant::now();
        let mut list = Downloads::default();
        let jobs = [(); 4].map(|()| job(JobState::Downloading));
        // Listed newest first.
        let [d, c, b, a] = jobs.each_ref().map(|job| job.id);
        list.reset(jobs.to_vec());
        let mut moved = |before: &[JobId], after: &[JobId]| {
            for row in &mut list.rows {
                row.remove_moved = None;
            }
            list.note_moved(before, after, start);
            [a, b, c, d].map(|id| list.get(id).expect("the row").remove_moved == Some(start))
        };
        // The second leaves: those below it move up.
        assert_eq!(moved(&[a, b, c, d], &[a, c, d]), [false, false, true, true]);
        // A new one on top moves all, and is new under the pointer itself.
        assert_eq!(moved(&[b, c, d], &[a, b, c, d]), [true; 4]);
        // The last leaves, or nothing does.
        assert_eq!(moved(&[a, b, c, d], &[a, b, c]), [false; 4]);
        assert_eq!(moved(&[a, b, c, d], &[a, b, c, d]), [false; 4]);
    }

    #[test]
    fn bytes_left_counts_what_is_under_way() {
        let mut list = Downloads::default();
        assert_eq!(list.bytes_left(), 0);
        list.reset(vec![
            // 750 to come.
            job(JobState::Downloading),
            // Waiting for a slot: 750 more.
            job(JobState::Queued),
            // Not coming until someone acts.
            job(JobState::Paused),
            job(failed()),
            job(JobState::Completed),
            // Size unknown.
            JobView {
                total: None,
                ..job(JobState::Downloading)
            },
            // More arrived than was announced: nothing is left, not less.
            JobView {
                downloaded: 2000,
                ..job(JobState::Downloading)
            },
        ]);
        assert_eq!(list.bytes_left(), 1500);
    }

    #[test]
    fn pause_all_and_resume_all_know_when_they_would_do_nothing() {
        let mut list = Downloads::default();
        assert!(!list.any_can_pause() && !list.any_can_resume());
        list.reset(vec![job(JobState::Completed), job(failed())]);
        assert!(!list.any_can_pause() && !list.any_can_resume());
        list.reset(vec![job(JobState::Queued)]);
        assert!(list.any_can_pause() && !list.any_can_resume());
        list.reset(vec![job(JobState::Paused)]);
        assert!(!list.any_can_pause() && list.any_can_resume());
    }

    /// Two links that were added in the same moment, and one before them.
    #[test]
    fn the_items_of_a_list_take_the_place_of_its_link() {
        let at = |created_at| JobView {
            created_at,
            ..job(JobState::Queued)
        };
        let item = |link: &JobView, path: &[usize]| {
            let mut item = at(link.created_at);
            let mut place = allmedia_core::PlaylistPlace::default();
            (place.root, place.path) = (Some(link.id), path.to_vec());
            item.details.playlist = Some(place);
            item
        };
        let (old, first, second) = (at(1), at(7), at(7));
        let items = [&[0][..], &[1, 0], &[1, 1], &[2]].map(|path| item(&first, path));
        let mut list = Downloads::default();
        list.reset(vec![old.clone(), first.clone(), second.clone()]);
        // The core tells of a list in a list last.
        for item in [&items[0], &items[3], &items[1], &items[2]] {
            assert!(list.apply(CoreEvent::Added(item.clone())));
        }
        assert!(list.apply(CoreEvent::Removed(first.id)));
        let ids = |jobs: &[&JobView]| jobs.iter().map(|job| job.id).collect::<Vec<_>>();
        let rows: Vec<JobId> = list.rows().iter().map(|row| row.job.id).collect();
        let [a, b, c, d] = &items;
        assert_eq!(rows, ids(&[&old, a, b, c, d, &second]));
        // The next link is the newest.
        let next = at(7);
        list.apply(CoreEvent::Added(next.clone()));
        assert_eq!(list.order(Filter::All)[0], next.id);
    }

    #[test]
    fn a_download_that_waits_for_its_quality_is_not_a_paused_one() {
        let mut list = Downloads::default();
        let (paused, waits) = (job(JobState::Paused), waiting());
        let (first, second) = (paused.id, waits.id);
        list.reset(vec![waits.clone()]);
        let counts = list.counts();
        assert_eq!((counts.active, counts.paused), (1, 0));
        assert_eq!(list.visible(Filter::Active), [0]);
        assert!(list.visible(Filter::Paused).is_empty());
        // Resuming says nothing about the quality: the core would refuse.
        assert!(!list.any_can_resume() && !list.any_can_pause());
        assert_eq!(list.toggle(&[second]), None);
        assert_eq!(list.bytes_left(), 0);
        list.reset(vec![paused, waits]);
        assert_eq!(list.resumable(&[first, second]), [first]);

        let mut row = list.get(second).unwrap().clone();
        assert_eq!(row.state().word(), "Choose quality");
        assert_eq!(
            (row.state().mark(), row.state().tone()),
            ("mark-queued", Tone::Queued)
        );
        assert_eq!(row.bar(), Bar::None);
        assert_eq!(row.progress_text(), (None, None));
        assert_eq!(row.rate_text(Day::today()), (None, None));
        assert_eq!(row.facts(), ["example.com"]);
        row.job.details.duration_ms = Some(768_000);
        assert_eq!(row.facts(), ["example.com", "12:48"]);
        // Its button stands at the end, as Retry does, and takes nothing away.
        assert_eq!(row.action(), Some(Action::Choose));
        assert!(!row.is_more_last() && !row.has_cancel());
        // Chosen: the mark of the choice may outlive the state.
        row.job.state = JobState::Queued;
        assert_eq!(row.state(), State::Queued);
    }

    #[test]
    fn the_window_looks_first_into_what_began_to_wait_while_it_ran() {
        let mut list = Downloads::default();
        let [old, mut new] = [waiting(), waiting()];
        new.state = JobState::Probing;
        new.details.awaiting_choice = false;
        list.reset(vec![old.clone(), new.clone()]);
        // From an earlier run: that is for the user.
        assert!(list.waits(old.id) && list.unopened().is_empty());

        new.state = JobState::Paused;
        new.details.awaiting_choice = true;
        let waits = CoreEvent::Changed(new.clone());
        list.apply(waits.clone());
        assert_eq!(list.unopened(), [new.id]);
        let row = list.get(new.id).unwrap();
        assert_eq!(row.state(), State::FindingMedia);
        assert_eq!(row.action(), Some(Action::Cancel));
        // The core takes neither before it has its answer.
        assert_eq!(list.toggle(&[new.id]), None);
        assert_eq!(list.waiting(), [old.id]);

        // It stays so, whatever else is said of it.
        list.apply(waits.clone());
        list.reset(vec![old.clone(), new.clone()]);
        assert_eq!(list.unopened(), [new.id]);
        list.leave_to_user(new.id, true);
        assert!(list.waits(new.id) && !list.is_unopened(new.id));
        list.apply(waits);
        list.reset(vec![old.clone(), new.clone()]);
        assert_eq!(list.waiting(), [old.id, new.id]);

        // One that the window missed is news as well.
        let missed = waiting();
        list.reset(vec![old, new, missed.clone()]);
        assert_eq!(list.unopened(), [missed.id]);
    }

    #[test]
    fn the_title_stands_for_a_name_until_there_is_a_file() {
        let mut list = Downloads::default();
        let mut page = waiting();
        page.name = "talk.html".to_owned();
        page.details.title = Some("A talk,\n  part 1.zip".to_owned());
        // As after a restart, when nobody has looked at the page yet.
        list.reset(vec![page.clone()]);
        let shown = |list: &Downloads| {
            let row = list.get(page.id).unwrap();
            (row.name().into_owned(), row.kind())
        };
        let title = "A talk, part 1.zip".to_owned();
        assert_eq!(shown(&list), (title.clone(), FileKind::Video));
        list.note_media(page.id, FileKind::Audio);
        assert_eq!(shown(&list), (title.clone(), FileKind::Audio));
        // Chosen, and not begun.
        let mut next = page.clone();
        next.state = JobState::Queued;
        next.details.awaiting_choice = false;
        list.apply(CoreEvent::Changed(next.clone()));
        assert_eq!(shown(&list), (title, FileKind::Audio));
        next.state = JobState::Downloading;
        next.name = "A talk, part 1.zip.mp4".to_owned();
        next.dest = Some(PathBuf::from("/downloads").join(&next.name));
        list.apply(CoreEvent::Changed(next.clone()));
        assert_eq!(shown(&list), (next.name, FileKind::Video));
    }

    #[test]
    fn a_page_without_a_title_is_named_by_its_link() {
        let mut page = waiting();
        (page.name, page.url) = ("song.mp3".into(), "https://example.com/song.mp3".into());
        for title in [None, Some(" \n".to_owned())] {
            page.details.title = title;
            let row = Row::new(page.clone());
            assert_eq!(row.name(), "song.mp3");
            assert_eq!(row.kind(), FileKind::Audio);
        }
        // Some are called by their address, with all that is in it.
        page.details.title = Some("https://me:pw@example.com/a?key=1".to_owned());
        assert_eq!(Row::new(page).name(), "https://example.com/a");
    }

    /// The core calls a download by its title until it has a file, so the
    /// type is in the link only.
    #[test]
    fn a_title_does_not_hide_that_the_link_is_of_a_song() {
        let mut page = waiting();
        page.url = "https://me:pw@example.com/song.mp3?key=1".into();
        for title in ["song", "A song.zip"] {
            page.name = title.to_owned();
            page.details.title = Some(title.to_owned());
            assert_eq!(Row::new(page.clone()).kind(), FileKind::Audio, "{title}");
        }
        // The end of a title says nothing, that of a chosen name does.
        page.url = "https://example.com/watch".into();
        page.name = "How to make an.mp3".to_owned();
        page.details.title = Some(page.name.clone());
        assert_eq!(Row::new(page.clone()).kind(), FileKind::Video);
        page.name = "mine.mp3".to_owned();
        assert_eq!(Row::new(page).kind(), FileKind::Audio);
    }

    #[test]
    fn what_failed_in_the_window_alone_stays_so_until_it_is_tried_again() {
        let mut list = Downloads::default();
        let waits = waiting();
        let id = waits.id;
        list.reset(vec![waits.clone()]);
        let mut gone = waits.clone();
        gone.state = failed();
        gone.details.failure = Some(FailureKind::NotFound);
        list.apply(CoreEvent::Changed(gone.clone()));
        let is_stuck = |list: &Downloads| {
            let row = list.get(id).unwrap();
            assert_eq!(row.is_stuck(), row.state() == State::Failed);
            row.is_stuck()
        };
        assert!(is_stuck(&list));
        assert_eq!(list.counts().attention, 1);
        assert!(list.waiting().is_empty());
        assert_eq!(list.toggle(&[id]), Some(Toggle::Resume(vec![id])));

        // The core goes on saying that it waits.
        list.apply(CoreEvent::Changed(waits.clone()));
        assert!(is_stuck(&list));
        list.reset(vec![waits.clone()]);
        assert!(is_stuck(&list));
        let row = list.get(id).unwrap();
        assert_eq!(row.job.details.failure, Some(FailureKind::NotFound));

        let again = list.let_wait_again(id).unwrap();
        assert_eq!(again, waits);
        list.apply(CoreEvent::Changed(again));
        assert!(!is_stuck(&list) && list.is_unopened(id));
        assert_eq!(list.let_wait_again(id), None);

        // Whatever else the core says of it counts.
        list.apply(CoreEvent::Changed(gone));
        let mut queued = waits;
        queued.state = JobState::Queued;
        queued.details.awaiting_choice = false;
        list.apply(CoreEvent::Changed(queued));
        assert_eq!(list.get(id).unwrap().state(), State::Queued);
    }

    #[test]
    fn those_that_wait_are_counted_from_the_oldest() {
        let mut list = Downloads::default();
        let jobs = [waiting(), job(JobState::Paused), waiting()];
        let ids = jobs.each_ref().map(|job| job.id);
        list.reset(jobs.to_vec());
        assert_eq!(list.waiting(), [ids[0], ids[2]]);
        // Whatever the order they are asked for in.
        assert_eq!(list.waiting_of(&[ids[2], ids[1], ids[0]]), [ids[0], ids[2]]);
        assert_eq!(list.waiting_of(&[ids[1]]), []);
        assert!(list.waits(ids[0]) && !list.waits(ids[1]) && !list.waits(JobId::new()));
    }

    #[test]
    fn a_failure_is_reported_once_with_its_technical_text() {
        let mut list = Downloads::default();
        let mut download = job(JobState::Downloading);
        list.reset(vec![download.clone()]);
        assert_eq!(
            list.newly_failed(&CoreEvent::Changed(download.clone())),
            None
        );

        download.state = failed();
        let event = CoreEvent::Changed(download.clone());
        assert_eq!(
            list.newly_failed(&event),
            Some(("file.zip".into(), "the server said no"))
        );
        list.apply(event.clone());
        // The same failure again is not news.
        assert_eq!(list.newly_failed(&event), None);
        // A download that arrives failed is.
        let other = CoreEvent::Added(job(failed()));
        assert!(list.newly_failed(&other).is_some());
        assert_eq!(list.newly_failed(&CoreEvent::Removed(download.id)), None);
    }

    #[test]
    fn every_filter_but_all_has_one_line_for_when_it_is_empty() {
        assert_eq!(Filter::All.empty_text(), None);
        for filter in &Filter::EVERY[1..] {
            let text = filter.empty_text().expect("a line");
            assert!(text.ends_with('.') && !text.contains('!'), "{text}");
        }
    }

    #[test]
    fn columns_leave_whole_at_the_two_widths() {
        use crate::theme::{
            COL_ACTIONS_W, COL_RATE_W, NAME_MIN_W, SIDEBAR_W, SLOT, SP_12, SP_16, WINDOW_DEFAULT,
            WINDOW_MIN,
        };
        assert_eq!(
            Columns::for_width(WINDOW_DEFAULT.0 - SIDEBAR_W),
            Columns::Full
        );
        assert_eq!(Columns::for_width(728.), Columns::Full);
        assert_eq!(Columns::for_width(727.), Columns::NoActions);
        assert_eq!(Columns::for_width(648.), Columns::NoActions);
        assert_eq!(Columns::for_width(647.), Columns::Narrow);
        assert_eq!(
            Columns::for_width(WINDOW_MIN.0 - SIDEBAR_W),
            Columns::Narrow
        );
        assert!(Columns::Full.has_actions());
        assert!(!Columns::NoActions.has_actions() && !Columns::Narrow.has_actions());
        assert!(Columns::NoActions.shows_bytes() && !Columns::Narrow.shows_bytes());

        // At each width where a layout begins, and at the smallest window,
        // the name still has its least width.
        let fixed = |columns: Columns| {
            let actions = if columns.has_actions() {
                SP_16 + COL_ACTIONS_W
            } else {
                0.
            };
            SP_16
                + SLOT.0
                + SP_12
                + SP_16
                + columns.progress_width()
                + SP_16
                + COL_RATE_W
                + actions
                + SP_16
        };
        for width in [728., 648., WINDOW_MIN.0 - SIDEBAR_W] {
            let name = width - fixed(Columns::for_width(width));
            assert!(name >= NAME_MIN_W, "{width}: the name has {name}");
        }
    }

    #[test]
    fn the_status_line_leaves_out_what_is_zero() {
        assert_eq!(status_text(0, 0, 0), "");
        assert_eq!(status_text(1, 0, 0), "1 item");
        assert_eq!(status_text(8, 0, 0), "8 items");
        assert_eq!(
            status_text(8, 0, 3 * 1024 * MB + 51 * MB),
            "8 items · 3.05 GB left"
        );
        assert_eq!(
            status_text(8, 1, 3 * 1024 * MB + 51 * MB),
            "8 items · 1 selected · 3.05 GB left"
        );
        assert_eq!(status_text(1204, 1204, 0), "1,204 items · 1,204 selected");
        assert_eq!(status_text(0, 0, 5 * MB), "5.00 MB left");
        assert_eq!(status_text(1204, 0, 0), "1,204 items");
    }

    #[test]
    fn links_are_told_from_words() {
        assert!(looks_like_link("https://example.org/a.zip"));
        assert!(looks_like_link("  ftp://example.org/a.zip"));
        assert!(looks_like_link("magnet:?xt=urn:btih:abc"));
        assert!(looks_like_link(" MAGNET:?xt=urn:btih:abc"));
        assert!(looks_like_link("this one: magnet:?xt=urn:btih:abc"));
        assert!(!looks_like_link(""));
        assert!(!looks_like_link("example"));
        assert!(!looks_like_link("a video about magnets"));
    }

    #[test]
    fn links_are_told_apart_by_the_space_between_them() {
        let one = "https://example.com/1.zip";
        for (text, links) in [
            (one, &[one][..]),
            ("  https://example.com/1.zip\n", &[one]),
            (
                "https://example.com/1.zip magnet:?xt=a\r\n\n\tnotalink",
                &[one, "magnet:?xt=a", "notalink"],
            ),
            ("See https://example.com/1.zip", &["See", one]),
            // A magnet link has no "://", and is one in capitals too.
            ("See magnet:?xt=a", &["See", "magnet:?xt=a"]),
            (
                "MAGNET:?xt=1\nMagnet:?xt=2",
                &["MAGNET:?xt=1", "Magnet:?xt=2"],
            ),
            // Nothing in it could be one, so nothing in it was meant as one.
            ("a video about magnets", &["a video about magnets"]),
            ("magnet: a film", &["magnet: a film"]),
            (" example ", &["example"]),
            (" \n", &[]),
        ] {
            assert_eq!(links_in(text), links, "{text:?}");
        }
    }

    #[test]
    fn only_a_download_under_way_is_a_transfer() {
        let mut list = Downloads::default();
        assert!(!list.is_transferring());
        for state in every_state() {
            let transfers = state == JobState::Downloading;
            list.reset(vec![job(state)]);
            assert_eq!(list.is_transferring(), transfers);
        }
    }

    #[test]
    fn the_speed_limit_follows_the_settings() {
        let mut list = Downloads::default();
        list.reset(Vec::new());
        assert_eq!(list.speed_limit(), None);
        let mut limited = Settings::default();
        let limit = Limit {
            on: true,
            kbs: 2 * 1024,
        };
        limited.apply(Change::LimitDownload(limit)).unwrap();
        let limited = std::sync::Arc::new(limited);
        assert!(list.apply(CoreEvent::Settings(limited.clone())));
        assert_eq!(list.speed_limit(), Some(2 * MB));
        // The same settings again change nothing on screen.
        assert!(!list.apply(CoreEvent::Settings(limited)));
        assert!(list.set_settings(&Settings::default()));
        assert_eq!(list.speed_limit(), None);
    }

    fn ids<const N: usize>() -> [JobId; N] {
        std::array::from_fn(|_| JobId::new())
    }

    #[test]
    fn a_click_selects_one_row_and_the_modifier_toggles() {
        let order = ids::<4>();
        let [a, b, c, _] = order;
        let mut s = Selection::default();
        assert!(s.shown(&order).is_empty());
        s.select(a);
        s.select(b);
        assert_eq!(s.shown(&order), [b]);
        s.toggle(a, &order);
        s.toggle(c, &order);
        // Always from the top, in whatever order they were clicked.
        assert_eq!(s.shown(&order), [a, b, c]);
        s.toggle(b, &order);
        assert_eq!(s.shown(&order), [a, c]);
        assert_eq!(s.cursor(), Some(b));
        assert!(s.contains(a) && !s.contains(b));
    }

    #[test]
    fn a_range_runs_from_the_row_last_chosen_either_way() {
        let order = ids::<5>();
        let mut s = Selection::default();
        // With nothing chosen before, it is a click.
        s.select_to(order[2], &order);
        assert_eq!(s.shown(&order), [order[2]]);
        s.select_to(order[4], &order);
        assert_eq!(s.shown(&order), order[2..=4]);
        // The start stays: the range turns around it.
        s.select_to(order[0], &order);
        assert_eq!(s.shown(&order), order[0..=2]);
        assert_eq!(s.cursor(), Some(order[0]));
        // A toggled row is the next range's start.
        s.toggle(order[4], &order);
        s.select_to(order[3], &order);
        assert_eq!(s.shown(&order), order[3..=4]);
    }

    #[test]
    fn arrows_move_the_selection_and_stop_at_the_ends() {
        let order = ids::<3>();
        let mut s = Selection::default();
        // The first press lands on the first row.
        assert_eq!(s.step(Step::Down, &order), Some(order[0]));
        assert_eq!(s.step(Step::Down, &order), Some(order[1]));
        assert_eq!(s.shown(&order), [order[1]]);
        assert_eq!(s.step(Step::Down, &order), Some(order[2]));
        assert_eq!(s.step(Step::Down, &order), Some(order[2]));
        s.select_all(&order);
        // From many rows it moves on from the one the keyboard is on.
        assert_eq!(s.step(Step::Up, &order), Some(order[1]));
        assert_eq!(s.shown(&order), [order[1]]);
        s.step(Step::Up, &order);
        assert_eq!(s.step(Step::Up, &order), Some(order[0]));
        assert_eq!(Selection::default().step(Step::Down, &[]), None);
    }

    #[test]
    fn the_keyboard_lands_on_the_selected_row_or_on_the_first() {
        let order = ids::<3>();
        let mut s = Selection::default();
        assert_eq!(s.land(&[]), None);
        assert_eq!(s.land(&order), Some(order[0]));
        assert_eq!(s.shown(&order), [order[0]]);
        s.select(order[2]);
        assert_eq!(s.land(&order), Some(order[2]));
        // Landing changes nothing about a selection that is there.
        s.toggle(order[1], &order);
        s.toggle(order[1], &order);
        assert_eq!(s.land(&order), Some(order[2]));
        assert_eq!(s.shown(&order), [order[2]]);
        // With the last row taken out of the selection none is left, and it
        // is the first row again, not the one the keyboard was on.
        s.toggle(order[2], &order);
        assert_eq!(s.cursor(), Some(order[2]));
        assert_eq!(s.land(&order), Some(order[0]));
    }

    #[test]
    fn a_filter_hides_selected_rows_and_brings_them_back() {
        let order = ids::<4>();
        let [a, b, c, d] = order;
        let mut s = Selection::default();
        s.select(b);
        s.toggle(d, &order);
        let filtered = [a, d];
        // Only what is on screen is acted on.
        assert_eq!(s.shown(&filtered), [d]);
        assert!(s.shown(&[a, c]).is_empty());
        assert_eq!(s.shown(&order), [b, d]);
        // A range cannot start at a row that is not there.
        s.select(b);
        s.select_to(d, &filtered);
        assert_eq!(s.shown(&order), [d]);
        // A selection made by hand under a filter leaves nothing behind it.
        s.select(b);
        s.toggle(a, &filtered);
        assert_eq!(s.shown(&order), [a]);
        s.select(b);
        s.select_all(&filtered);
        assert_eq!(s.shown(&order), [a, d]);
        assert_eq!(s.cursor(), Some(a));
        // The row the keyboard was on is hidden: it starts at the top.
        s.select(b);
        assert_eq!(s.step(Step::Down, &filtered), Some(a));
    }

    /// A row leaves the list, as the window sees it.
    fn remove(s: &mut Selection, id: JobId, before: &[JobId]) -> Vec<JobId> {
        let after: Vec<JobId> = before
            .iter()
            .copied()
            .filter(|&other| other != id)
            .collect();
        s.follow(before, &after);
        s.forget(id);
        after
    }

    #[test]
    fn removed_rows_leave_the_selection_and_the_keyboard_keeps_its_place() {
        let order = ids::<4>();
        let [a, b, c, d] = order;
        let mut s = Selection::default();
        s.select(b);
        s.toggle(c, &order);
        let order = remove(&mut s, c, &order);
        assert_eq!(s.shown(&order), [b]);
        assert_eq!(s.cursor(), Some(d));
        let order = remove(&mut s, d, &order);
        assert_eq!(s.cursor(), Some(b));
        // With the only selected row gone nothing is selected, so a second
        // press of the key does nothing; an arrow takes the next row.
        let order = remove(&mut s, b, &order);
        assert!(s.shown(&order).is_empty());
        assert_eq!(s.step(Step::Down, &order), Some(a));
        remove(&mut s, a, &order);
        assert_eq!(s, Selection::default());
        // A row that was not selected takes nothing with it.
        s.select(b);
        remove(&mut s, a, &[a, b]);
        assert_eq!((s.shown(&[b]), s.cursor()), (vec![b], Some(b)));
    }

    #[test]
    fn a_row_that_leaves_the_filter_gives_its_place_to_the_next() {
        let (mut list, jobs) = list_of(&[
            JobState::Downloading,
            JobState::Downloading,
            JobState::Downloading,
        ]);
        let order = list.order(Filter::Active);
        let mut s = Selection::default();
        s.select(order[1]);
        // Space pauses it under Active.
        let mut pause = |id: JobId, s: &mut Selection| {
            let before = list.order(Filter::Active);
            let job = list.get(id).expect("the row").job.clone();
            list.apply(changed(&job, JobState::Paused));
            let after = list.order(Filter::Active);
            s.follow(&before, &after);
            after
        };
        let active = pause(order[1], &mut s);
        assert!(s.shown(&active).is_empty());
        let paused = s.clone();
        assert_eq!(s.step(Step::Down, &active), Some(order[2]));
        // Paused, it is still selected where it can be seen.
        assert_eq!(paused.shown(&jobs), [order[1]]);

        // The last row passes the place up, and the only one keeps it.
        let active = pause(order[2], &mut s);
        assert_eq!((active.len(), s.cursor()), (1, Some(order[0])));
        assert!(pause(order[0], &mut s).is_empty());
        assert_eq!(s.cursor(), Some(order[0]));
    }

    #[test]
    fn a_fresh_list_drops_what_it_no_longer_holds() {
        let order = ids::<3>();
        let mut s = Selection::default();
        s.select_all(&order);
        s.keep(|id| id != order[0]);
        assert_eq!(s.shown(&order), order[1..]);
        assert_eq!(s.cursor(), None);
    }

    #[test]
    fn the_selection_follows_its_rows_through_updates() {
        let mut list = Downloads::default();
        let (a, b) = (job(JobState::Downloading), job(JobState::Paused));
        list.reset(vec![a.clone(), b.clone()]);
        let mut s = Selection::default();
        s.select(a.id);
        list.apply(CoreEvent::Added(job(JobState::Queued)));
        list.apply(progress(a.id, 600));
        assert_eq!(list.order(Filter::All)[2], a.id);
        assert_eq!(s.shown(&list.order(Filter::All)), [a.id]);
        // It leaves the filter it is shown in, and waits in the next.
        assert_eq!(s.shown(&list.order(Filter::Active)), [a.id]);
        list.apply(changed(&a, JobState::Completed));
        assert!(s.shown(&list.order(Filter::Active)).is_empty());
        assert_eq!(s.shown(&list.order(Filter::Done)), [a.id]);
    }

    fn list_of(states: &[JobState]) -> (Downloads, Vec<JobId>) {
        let jobs: Vec<JobView> = states.iter().cloned().map(job).collect();
        let ids = jobs.iter().map(|job| job.id).collect();
        let mut list = Downloads::default();
        list.reset(jobs);
        (list, ids)
    }

    #[test]
    fn no_action_touches_a_selected_row_the_filter_hides() {
        let (mut list, ids) = list_of(&[
            JobState::Queued,
            JobState::Paused,
            failed(),
            JobState::Completed,
        ]);
        for (at, row) in list.rows.iter_mut().enumerate() {
            row.job.downloaded = 0;
            row.job.dest = Some("/tmp/file.zip".into());
            row.job.url = format!("https://example.com/{at}");
        }
        let [queued, paused, broken, done] = ids[..] else {
            panic!("four downloads");
        };
        let mut s = Selection::default();
        s.select_all(&list.order(Filter::All));
        // What each action would take while this filter is on.
        let taken = |filter| {
            let shown = s.shown(&list.order(filter));
            (
                list.toggle(&shown),
                list.failed(&shown),
                list.finished(&shown, s.cursor()),
                list.links(&shown),
                list.failure_report(&shown, &only("~")).is_empty(),
            )
        };
        let link = |at| format!("https://example.com/{at}");
        let resume = |id| Some(Toggle::Resume(vec![id]));
        assert_eq!(
            taken(Filter::Paused),
            (resume(paused), vec![], None, link(1), true)
        );
        assert_eq!(
            taken(Filter::Done),
            (None, vec![], Some(done), link(3), true)
        );
        assert_eq!(
            taken(Filter::NeedsAttention),
            (resume(broken), vec![broken], None, link(2), false)
        );
        assert_eq!(
            taken(Filter::Active),
            (
                Some(Toggle::Pause(vec![queued])),
                vec![],
                None,
                link(0),
                true
            )
        );
    }

    #[test]
    fn space_goes_one_way_for_the_whole_selection() {
        let (list, ids) = list_of(&[
            JobState::Downloading,
            JobState::Queued,
            JobState::Paused,
            failed(),
            JobState::Completed,
        ]);
        // Anything that can pause: it pauses, those that wait first.
        assert_eq!(list.toggle(&ids), Some(Toggle::Pause(vec![ids[1], ids[0]])));
        // As listed, newest first; resumed oldest first.
        assert_eq!(
            list.toggle(&[ids[4], ids[3], ids[2]]),
            Some(Toggle::Resume(vec![ids[2], ids[3]]))
        );
        assert_eq!(list.toggle(&[ids[4]]), None);
        assert_eq!(list.toggle(&[]), None);
        assert_eq!(list.failed(&ids), [ids[3]]);
    }

    #[test]
    fn return_opens_the_finished_download_the_keyboard_is_on() {
        let (mut list, ids) = list_of(&[
            JobState::Completed,
            JobState::Paused,
            JobState::Completed,
            JobState::Completed,
        ]);
        // Without a file there is nothing to open.
        assert_eq!(list.finished(&ids, None), None);
        for row in &mut list.rows[..3] {
            row.job.dest = Some("/tmp/file.zip".into());
        }
        assert_eq!(list.finished(&ids, Some(ids[2])), Some(ids[2]));
        assert_eq!(list.finished(&ids, Some(ids[1])), Some(ids[0]));
        assert_eq!(list.finished(&ids[1..2], Some(ids[1])), None);
    }

    #[test]
    fn no_unfinished_download_leaves_without_a_question() {
        for state in every_state() {
            for downloaded in [0, 250] {
                let (mut list, ids) = list_of(&[state.clone(), JobState::Completed]);
                list.rows[0].job.downloaded = downloaded;
                let is_done = state == JobState::Completed;
                for ids in [&ids[..1], &ids] {
                    let question = list.remove_question(ids);
                    assert_eq!(question.is_none(), is_done, "{state:?} with {downloaded}");
                }
            }
        }
        let (list, ids) = list_of(&[JobState::Completed]);
        assert!(list.remove_question(&ids).is_none());
        assert!(list.remove_question(&[]).is_none());
    }

    #[test]
    fn a_question_counts_every_download_that_is_not_done() {
        let body = |states: &[JobState], on_disk: &[u64]| {
            let (mut list, ids) = list_of(states);
            for (row, &on_disk) in list.rows.iter_mut().zip(on_disk) {
                row.job.downloaded = on_disk;
            }
            list.remove_question(&ids).unwrap().body
        };
        let [queued, done] = [JobState::Queued, JobState::Completed];
        assert_eq!(
            body(&[queued.clone(), failed(), failed()], &[0, 0, 0]),
            "They aren’t finished. To get them later, add their links again."
        );
        let mixed = [queued, failed(), done];
        assert_eq!(
            body(&mixed, &[0, 0, 1000]),
            "2 of them aren’t finished. To get them later, add their links again."
        );
        // What the finished one has on disk is not counted: it stays.
        assert_eq!(
            body(&mixed, &[0, 5 << 20, 1000]),
            "2 of them aren’t finished. The 5.00 MB they have on disk will be deleted."
        );
    }

    #[test]
    fn links_and_failures_are_copied_as_text() {
        let (list, ids) = list_of(&[JobState::Paused, failed()]);
        let link = "https://example.com/file.zip";
        assert_eq!(list.links(&ids), format!("{link}\n{link}"));
        let report = list.failure_report(&ids, &only("~"));
        let message = failures::UNKNOWN;
        assert_eq!(
            report,
            format!("file.zip\n{link}\n{message}\nthe server said no")
        );
        assert_eq!(list.failure_report(&ids[..1], &only("~")), "");
    }

    #[test]
    fn a_name_that_is_a_link_is_clean_wherever_it_is_said() {
        // The core has no better name for a link without a path.
        let link = "http://bob:hunter2@h.test:8080/?token=tok3n";
        let named = |state| JobView {
            url: link.to_owned(),
            name: link.to_owned(),
            dest: Some("/nowhere/a".into()),
            ..job(state)
        };
        let event = CoreEvent::Added(named(failed()));
        let mut list = Downloads::default();
        list.reset(vec![named(JobState::Completed), named(failed())]);
        let ids: Vec<_> = list.rows().iter().map(|row| row.job.id).collect();
        let (logged, _) = list.newly_failed(&event).unwrap();
        for said in [
            logged,
            list.rows()[0].name().into_owned(),
            list.remove_question(&ids[1..]).unwrap().title,
            list.delete_question(&ids[..1]).title,
            list.failure_report(&ids, &only("~")),
        ] {
            assert!(said.contains("http://h.test:8080/"), "{said}");
            for secret in ["bob", "hunter2", "token", "tok3n"] {
                assert!(!said.contains(secret), "{said}");
            }
        }
    }

    #[test]
    fn a_report_has_no_login_and_no_query() {
        let link = "https://bob:hunter2@h.test/v?token=tok3n";
        let mut broken = job(JobState::Failed {
            reason: format!("no video or audio found on {link}, sorry"),
        });
        broken.url = link.to_owned();
        let ids = [broken.id];
        let mut list = Downloads::default();
        list.reset(vec![broken]);
        let report = list.failure_report(&ids, &only("~"));
        assert!(report.contains("h.test/v"), "{report}");
        for secret in ["bob", "hunter2", "token", "tok3n"] {
            assert!(!report.contains(secret), "{report}");
        }
        // The link itself is another matter: it is what was asked for.
        assert_eq!(list.links(&ids), link);
    }
}
