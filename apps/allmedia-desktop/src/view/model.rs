//! What the window shows, as plain data: no gpui types, so it can be tested
//! without a window.

// Some of this is read only by regions that are restyled in later commits.
// The allowance goes with the last of them.
#![allow(dead_code)]

use allmedia_core::{CoreEvent, JobId, JobProgress, JobState, JobView};

/// One line in the list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub(super) job: JobView,
    pub(super) speed: u64,
    pub(super) eta: Option<u64>,
    pub(super) connections: u16,
}

impl Row {
    pub(super) fn new(job: JobView) -> Self {
        Self {
            job,
            speed: 0,
            eta: None,
            connections: 0,
        }
    }

    pub(super) fn fraction(&self) -> Option<f32> {
        match self.job.total {
            Some(0) => Some(1.0),
            Some(t) => Some(self.job.downloaded as f32 / t as f32),
            None => None,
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

    pub(super) fn matches(self, state: &JobState) -> bool {
        match self {
            Self::All => true,
            // Waiting for a slot counts as active: it will start by itself.
            Self::Active => matches!(
                state,
                JobState::Queued | JobState::Probing | JobState::Downloading | JobState::Finalizing
            ),
            Self::Paused => *state == JobState::Paused,
            Self::Done => *state == JobState::Completed,
            Self::NeedsAttention => matches!(state, JobState::Failed { .. }),
        }
    }
}

/// What a download is doing, in the fixed words the window uses for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Queued,
    FindingMedia,
    Downloading,
    Paused,
    Finishing,
    Done,
    Failed,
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
}

impl State {
    pub(super) fn of(state: &JobState) -> Self {
        match state {
            JobState::Queued => Self::Queued,
            JobState::Probing => Self::FindingMedia,
            JobState::Downloading => Self::Downloading,
            JobState::Paused => Self::Paused,
            JobState::Finalizing => Self::Finishing,
            JobState::Completed => Self::Done,
            JobState::Failed { .. } => Self::Failed,
        }
    }

    /// The same word in the row, the sidebar and anywhere else.
    pub(super) fn word(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::FindingMedia => "Finding media",
            Self::Downloading => "Downloading",
            Self::Paused => "Paused",
            Self::Finishing => "Finishing",
            Self::Done => "Done",
            Self::Failed => "Failed",
        }
    }

    /// The 12 px mark before the word. Each has its own outline, so a state
    /// reads without colour; the two working states share the spinner and
    /// the word tells them apart.
    pub(super) fn mark(self) -> &'static str {
        match self {
            Self::Queued => "mark-queued",
            Self::FindingMedia | Self::Finishing => "mark-spinner",
            Self::Downloading => "mark-down",
            Self::Paused => "mark-paused",
            Self::Done => "mark-done",
            Self::Failed => "mark-failed",
        }
    }

    /// Working, with no number to show for it: the mark turns.
    pub(super) fn is_busy(self) -> bool {
        matches!(self, Self::FindingMedia | Self::Finishing)
    }

    pub(super) fn tone(self) -> Tone {
        match self {
            Self::FindingMedia | Self::Downloading | Self::Finishing => Tone::Downloading,
            Self::Paused => Tone::Paused,
            Self::Queued => Tone::Queued,
            Self::Done => Tone::Done,
            Self::Failed => Tone::Failed,
        }
    }
}

/// How many downloads each filter holds, counted in one pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) all: usize,
    pub(super) active: usize,
    pub(super) paused: usize,
    pub(super) done: usize,
    pub(super) attention: usize,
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

    fn add(&mut self, state: &JobState) {
        self.all += 1;
        match state {
            JobState::Queued | JobState::Probing | JobState::Downloading | JobState::Finalizing => {
                self.active += 1
            }
            JobState::Paused => self.paused += 1,
            JobState::Completed => self.done += 1,
            JobState::Failed { .. } => self.attention += 1,
        }
    }
}

/// Every download the core knows, oldest first, kept current from its events.
#[derive(Debug, Default)]
pub(super) struct Downloads {
    rows: Vec<Row>,
}

impl Downloads {
    pub(super) fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Replaces everything with a fresh list from the core.
    pub(super) fn reset(&mut self, jobs: Vec<JobView>) {
        self.rows = jobs.into_iter().map(Row::new).collect();
    }

    /// Applies one event. Returns whether anything on screen may have changed.
    pub(super) fn apply(&mut self, event: CoreEvent) -> bool {
        match event {
            CoreEvent::Added(job) => match self.position(job.id) {
                Some(i) => self.rows[i].job = job,
                None => self.rows.push(Row::new(job)),
            },
            CoreEvent::Changed(job) => {
                if let Some(i) = self.position(job.id) {
                    let row = &mut self.rows[i];
                    // Saved progress lags the live numbers; don't jump back.
                    let downloaded = if job.state.is_active() {
                        row.job.downloaded.max(job.downloaded)
                    } else {
                        job.downloaded
                    };
                    if !job.state.is_active() {
                        row.speed = 0;
                        row.eta = None;
                        row.connections = 0;
                    }
                    row.job = JobView { downloaded, ..job };
                }
            }
            CoreEvent::Removed(id) => self.rows.retain(|r| r.job.id != id),
            CoreEvent::Progress(batch) => {
                for p in batch {
                    self.progress(&p);
                }
            }
            CoreEvent::Settings(_) => return false,
        }
        true
    }

    fn progress(&mut self, p: &JobProgress) {
        let Some(i) = self.position(p.id) else {
            return;
        };
        let row = &mut self.rows[i];
        row.job.downloaded = p.downloaded;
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

    /// Bytes per second over all downloads.
    pub(super) fn total_speed(&self) -> u64 {
        self.rows.iter().map(|r| r.speed).sum()
    }

    pub(super) fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for row in &self.rows {
            counts.add(&row.job.state);
        }
        counts
    }

    /// Indices of the rows a filter holds, newest first.
    pub(super) fn visible(&self, filter: Filter) -> Vec<usize> {
        (0..self.rows.len())
            .rev()
            .filter(|&i| filter.matches(&self.rows[i].job.state))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        }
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
            assert!(Filter::All.matches(&state), "{state:?}");
        }
    }

    #[test]
    fn every_state_is_in_exactly_one_filter_below_all() {
        for state in every_state() {
            let holders = Filter::EVERY
                .iter()
                .filter(|f| **f != Filter::All && f.matches(&state))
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
            assert!(Filter::Active.matches(&state), "{state:?}");
        }
        assert!(Filter::Paused.matches(&JobState::Paused));
        assert!(Filter::Done.matches(&JobState::Completed));
        assert!(Filter::NeedsAttention.matches(&failed()));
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
        }])
    }

    #[test]
    fn added_twice_updates_and_does_not_duplicate() {
        let mut list = Downloads::default();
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
            .map(|state| State::of(state).word())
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
            .map(|state| State::of(state).mark())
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
            let state = State::of(&state);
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
            }
        );
        for filter in Filter::EVERY {
            assert_eq!(counts.of(filter), list.visible(filter).len(), "{filter:?}");
        }
    }
}
