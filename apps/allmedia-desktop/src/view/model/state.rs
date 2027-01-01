//! What a download is doing, and how that is said.

use allmedia_core::{DiskProblem, FailureKind, JobState, JobView, TorrentFacts, TorrentStage};

/// What a download is doing, in the fixed words the window uses for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum State {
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
pub(in crate::view) enum Tone {
    Downloading,
    Paused,
    Queued,
    Done,
    Failed,
    Warning,
}

impl State {
    pub(super) fn of(job: &JobView) -> Self {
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
    pub(in crate::view) fn is_choice(self) -> bool {
        matches!(self, Self::ChooseQuality | Self::ChooseFiles)
    }

    /// Stopped until something is there that the user can see to, or that
    /// comes back by itself.
    pub(in crate::view) fn needs_action(self) -> bool {
        matches!(self, Self::NeedsFfmpeg | Self::NoNetwork | Self::DiskFull)
    }

    /// Nothing goes on, and what is on disk is still to be added to.
    pub(super) fn is_at_rest(self) -> bool {
        matches!(self, Self::Queued | Self::Scheduled | Self::Paused) || self.needs_action()
    }

    /// The same word in the row, the sidebar and anywhere else.
    pub(in crate::view) fn word(self) -> &'static str {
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
    pub(in crate::view) fn mark(self) -> &'static str {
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
    pub(in crate::view) fn is_busy(self) -> bool {
        matches!(
            self,
            Self::FindingMedia | Self::GettingDetails | Self::Checking | Self::Finishing
        )
    }

    pub(in crate::view) fn tone(self) -> Tone {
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
