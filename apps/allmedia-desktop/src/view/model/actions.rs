//! What can be done with a download, or with several: the first button of a
//! row, what an action takes of a selection, and what is asked before it.

use allmedia_core::JobId;

use super::{
    super::{needs::Surroundings, words},
    Downloads, Row, State,
};

/// The first action of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum Action {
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
    pub(in crate::view) fn name(self) -> &'static str {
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

    pub(in crate::view) fn icon(self) -> &'static str {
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

impl Row {
    /// Whether pausing would keep it from going on.
    fn can_pause(&self) -> bool {
        self.job.state.can_pause()
            || self.job.details.waits_for_network
            || (self.is_sending() && self.state() != State::Paused)
    }

    /// The first thing to do with this row.
    pub(in crate::view) fn action(&self) -> Option<Action> {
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
    pub(super) fn has_cancel(&self) -> bool {
        self.action() == Some(Action::Cancel)
    }

    /// Whether More is the button at the row's end. On a row that needs its
    /// user that is Retry, "Settings…", "Import cookies…", "Get a fresh link"
    /// or "Choose…", and More stands before it.
    pub(in crate::view) fn is_more_last(&self) -> bool {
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

/// What pausing or resuming a selection does: one direction for all of it.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::view) enum Toggle {
    Pause(Vec<JobId>),
    Resume(Vec<JobId>),
}

/// What a dialog asks before something is lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::view) struct Question {
    pub(in crate::view) title: String,
    pub(in crate::view) body: String,
    /// The verb of the title, on the button that does it.
    pub(in crate::view) action: &'static str,
    /// A checkbox that offers to delete finished files as well.
    pub(in crate::view) option: Option<&'static str>,
    /// Something is lost by it.
    pub(in crate::view) is_danger: bool,
}

impl Downloads {
    /// What Space does to these downloads: while any of them can be paused
    /// it pauses, otherwise it resumes, and tries a failed one again. None
    /// when neither would do anything.
    pub(in crate::view) fn toggle(&self, ids: &[JobId]) -> Option<Toggle> {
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
    pub(in crate::view) fn pausable(&self, ids: &[JobId]) -> Vec<JobId> {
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
    pub(in crate::view) fn resumable(&self, ids: &[JobId]) -> Vec<JobId> {
        let can = |row: &Row| row.state() == State::Paused || row.has_failed();
        let resume = self.those(ids, can);
        ids_of(&resume.into_iter().rev().collect::<Vec<_>>())
    }

    /// Those that wait for their turn or for their time, the oldest first.
    pub(in crate::view) fn queued(&self, ids: &[JobId]) -> Vec<JobId> {
        let waits = |row: &Row| matches!(row.state(), State::Queued | State::Scheduled);
        let queued = self.those(ids, waits);
        ids_of(&queued.into_iter().rev().collect::<Vec<_>>())
    }

    /// Those of these downloads that are in the list.
    pub(in crate::view) fn present(&self, ids: &[JobId]) -> Vec<JobId> {
        ids_of(&self.those(ids, |_| true))
    }

    /// The failed ones of these downloads, the oldest first as they are tried
    /// again.
    pub(in crate::view) fn failed(&self, ids: &[JobId]) -> Vec<JobId> {
        let failed = self.those(ids, Row::has_failed);
        ids_of(&failed.into_iter().rev().collect::<Vec<_>>())
    }

    /// The finished one to open or to show: the one the keyboard is on, or
    /// the first of them.
    pub(in crate::view) fn finished(&self, ids: &[JobId], cursor: Option<JobId>) -> Option<JobId> {
        let done = self.with_file(ids);
        let on = cursor.filter(|id| done.contains(id));
        on.or(done.first().copied())
    }

    /// The finished ones that have a file to delete.
    pub(in crate::view) fn with_file(&self, ids: &[JobId]) -> Vec<JobId> {
        ids_of(&self.those(ids, |row| row.is_done() && row.job.dest.is_some()))
    }

    /// What is asked before these downloads leave the list, or `None` when
    /// all of them are done and nothing is asked. A torrent that still sends
    /// is not done.
    pub(in crate::view) fn remove_question(&self, ids: &[JobId]) -> Option<Question> {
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
    pub(in crate::view) fn delete_question(&self, ids: &[JobId]) -> Question {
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
    pub(in crate::view) fn sending(&self, ids: &[JobId]) -> Vec<JobId> {
        ids_of(&self.those(ids, Row::is_sending))
    }

    /// Those that have stopped sending for good, and can send again.
    pub(in crate::view) fn sent(&self, ids: &[JobId]) -> Vec<JobId> {
        ids_of(&self.those(ids, Row::has_sent))
    }

    /// The torrents that still get pieces, whose order can be chosen.
    pub(in crate::view) fn with_order(&self, ids: &[JobId]) -> Vec<JobId> {
        let has_order = |row: &Row| {
            let is_known = row.torrent().is_some_and(|t| t.files.is_some());
            is_known && !row.is_done() && !row.waits()
        };
        ids_of(&self.those(ids, has_order))
    }

    /// Whether all of these torrents that still get pieces get them in order.
    pub(in crate::view) fn are_in_order(&self, ids: &[JobId]) -> bool {
        let of_order = self.with_order(ids);
        let in_order = |row: &Row| row.torrent().is_some_and(|t| t.is_sequential);
        !of_order.is_empty() && self.those(&of_order, in_order).len() == of_order.len()
    }

    /// Whether the choice that these downloads wait for is one of files.
    pub(in crate::view) fn choose_files(&self, ids: &[JobId]) -> bool {
        let waiting = self.those(ids, Row::waits);
        !waiting.is_empty() && waiting.iter().all(|row| row.is_torrent())
    }

    /// Whether what these downloads are found by again are magnet links.
    pub(in crate::view) fn have_magnets(&self, ids: &[JobId]) -> bool {
        let rows = self.those(ids, |_| true);
        !rows.is_empty() && rows.iter().all(|row| row.has_magnet())
    }

    /// The links of these downloads, one on a line.
    pub(in crate::view) fn links(&self, ids: &[JobId]) -> String {
        let rows = self.those(ids, |_| true);
        let links: Vec<&str> = rows.iter().map(|row| row.job.url.as_str()).collect();
        links.join("\n")
    }

    /// What a report about these downloads needs: for each failed one its
    /// name, its link, the message and the technical text. A report is given
    /// to others, so no link in it has its query or its login.
    pub(in crate::view) fn failure_report(&self, ids: &[JobId], around: &Surroundings) -> String {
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

    /// Whether "pause all" would do anything.
    pub(in crate::view) fn any_can_pause(&self) -> bool {
        self.rows.iter().any(Row::can_pause)
    }

    /// Whether "resume all" would do anything. A failed download is not
    /// resumed with the rest: it is retried on its own.
    pub(in crate::view) fn any_can_resume(&self) -> bool {
        self.rows.iter().any(|r| r.state() == State::Paused)
    }
}

fn ids_of(rows: &[&Row]) -> Vec<JobId> {
    rows.iter().map(|row| row.job.id).collect()
}
