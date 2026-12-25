//! What the window shows, as plain data: no gpui types, so it can be tested
//! without a window.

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
}
