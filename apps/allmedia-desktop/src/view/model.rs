//! What the window shows, as plain data: no gpui types, so it can be tested
//! without a window.

use allmedia_core::{JobState, JobView};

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

/// The sidebar's sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Filter {
    All,
    Active,
    Paused,
    Completed,
    Failed,
}

impl Filter {
    pub(super) const EVERY: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Paused,
        Self::Completed,
        Self::Failed,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "All downloads",
            Self::Active => "Downloading",
            Self::Paused => "Paused",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }

    pub(super) fn icon(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "done",
            Self::Failed => "failed",
        }
    }

    pub(super) fn matches(self, state: &JobState) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(
                state,
                JobState::Queued | JobState::Probing | JobState::Downloading | JobState::Finalizing
            ),
            Self::Paused => *state == JobState::Paused,
            Self::Completed => *state == JobState::Completed,
            Self::Failed => matches!(state, JobState::Failed { .. }),
        }
    }
}

#[cfg(test)]
mod tests {
    use allmedia_core::JobId;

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
        assert!(Filter::Completed.matches(&JobState::Completed));
        assert!(Filter::Failed.matches(&failed()));
    }
}
