use serde::{Deserialize, Serialize};

/// What a job downloads. Every kind goes through the same queues, scheduler
/// and speed limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    /// A plain link handled by the accelerator.
    Http,
    /// Media found by an extractor (may be several streams merged).
    Media,
    Torrent,
}

/// Job lifecycle: `Queued → Probing → Downloading ⇄ Paused → Finalizing → Completed | Failed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState {
    Queued,
    /// Checking size, range support and filename (or running the extractor).
    Probing,
    Downloading,
    Paused,
    /// Merging, remuxing, moving the partial file into place.
    Finalizing,
    Completed,
    Failed {
        reason: String,
    },
}

impl JobState {
    /// The job will not change again unless the user retries it.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed { .. })
    }

    /// The job is using network or disk right now.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Probing | Self::Downloading | Self::Finalizing)
    }

    pub fn can_pause(&self) -> bool {
        matches!(self, Self::Queued | Self::Probing | Self::Downloading)
    }

    pub fn can_resume(&self) -> bool {
        matches!(self, Self::Paused | Self::Failed { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_predicates() {
        assert!(JobState::Completed.is_terminal());
        assert!(JobState::Failed { reason: "x".into() }.is_terminal());
        assert!(!JobState::Paused.is_terminal());
        assert!(JobState::Downloading.is_active());
        assert!(!JobState::Queued.is_active());
        assert!(JobState::Downloading.can_pause());
        assert!(!JobState::Completed.can_pause());
        assert!(JobState::Paused.can_resume());
        assert!(JobState::Failed { reason: "x".into() }.can_resume());
    }

    #[test]
    fn state_serializes_with_tag() {
        let json = serde_json::to_string(&JobState::Failed {
            reason: "403".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"state":"failed","reason":"403"}"#);
        let json = serde_json::to_string(&JobState::Downloading).unwrap();
        assert_eq!(json, r#"{"state":"downloading"}"#);
    }
}
