//! The filters of the sidebar: which downloads each holds, and how many.

use allmedia_core::JobId;

use super::{Downloads, Known, State};

/// The sidebar's filters. Every state is in exactly one of the four below
/// All, so a download can always be found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum Filter {
    All,
    Active,
    Paused,
    Done,
    NeedsAttention,
}

impl Filter {
    pub(in crate::view) const EVERY: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Paused,
        Self::Done,
        Self::NeedsAttention,
    ];

    /// The filter under this one, or over it. The first and the last are the
    /// ends.
    pub(in crate::view) fn beside(self, down: bool) -> Self {
        let at = Self::EVERY.iter().position(|&other| other == self);
        let to = at.map(|at| if down { at + 1 } else { at.saturating_sub(1) });
        to.and_then(|to| Self::EVERY.get(to).copied())
            .unwrap_or(self)
    }

    pub(in crate::view) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active",
            Self::Paused => "Paused",
            Self::Done => "Done",
            Self::NeedsAttention => "Needs attention",
        }
    }

    pub(in crate::view) fn icon(self) -> &'static str {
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
    pub(in crate::view) fn empty_text(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Active => Some("Nothing is downloading."),
            Self::Paused => Some("No paused downloads."),
            Self::Done => Some("No finished downloads yet."),
            Self::NeedsAttention => Some("Nothing needs attention."),
        }
    }

    pub(in crate::view) fn matches(self, state: State) -> bool {
        self == Self::All || self == Self::of(state)
    }

    /// The one filter below All that holds this state.
    pub(super) fn of(state: State) -> Self {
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

/// How many downloads each filter holds, counted in one pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::view) struct Counts {
    pub(in crate::view) all: usize,
    pub(in crate::view) active: usize,
    pub(in crate::view) paused: usize,
    pub(in crate::view) done: usize,
    pub(in crate::view) attention: usize,
    /// How many of those that need attention have failed for good.
    pub(in crate::view) failed: usize,
}

impl Counts {
    pub(in crate::view) fn of(self, filter: Filter) -> usize {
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

/// What the list area shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum Area {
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

impl Downloads {
    pub(in crate::view) fn area(&self, filter: Filter) -> Area {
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

    /// The downloads a filter holds, in the order they are listed.
    pub(in crate::view) fn order(&self, filter: Filter) -> Vec<JobId> {
        let visible = self.visible(filter);
        visible.into_iter().map(|i| self.rows[i].job.id).collect()
    }

    pub(in crate::view) fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for row in &self.rows {
            counts.add(row.state());
        }
        counts
    }

    /// Indices of the rows a filter holds, newest first.
    pub(in crate::view) fn visible(&self, filter: Filter) -> Vec<usize> {
        (0..self.rows.len())
            .rev()
            .filter(|&i| filter.matches(self.rows[i].state()))
            .collect()
    }
}
