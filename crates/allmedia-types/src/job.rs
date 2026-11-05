use serde::{Deserialize, Serialize};

use crate::JobId;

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

/// One byte range of a segmented download. `end` is inclusive, matching
/// HTTP `Range: bytes=start-end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    /// Bytes written so far, counted from `start`.
    pub downloaded: u64,
}

impl Segment {
    pub fn new(start: u64, end: u64) -> Self {
        debug_assert!(start <= end, "segment start {start} > end {end}");
        Self {
            start,
            end,
            downloaded: 0,
        }
    }

    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// Offset of the next byte to fetch.
    pub fn cursor(&self) -> u64 {
        self.start + self.downloaded
    }

    pub fn remaining(&self) -> u64 {
        self.len().saturating_sub(self.downloaded)
    }

    pub fn is_done(&self) -> bool {
        self.remaining() == 0
    }

    /// Value for the HTTP `Range` header covering what is still missing.
    pub fn range_header(&self) -> String {
        format!("bytes={}-{}", self.cursor(), self.end)
    }
}

/// A snapshot of how far a job has got. The core sends these in batches about
/// 10 times a second, not once per chunk.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub job: JobId,
    pub downloaded: u64,
    /// `None` when the server doesn't say (chunked responses, live streams).
    pub total: Option<u64>,
    /// Smoothed speed in bytes per second.
    pub speed_bps: u64,
    pub connections: u16,
}

impl Progress {
    /// Completion between 0.0 and 1.0, if the total is known.
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total?;
        if total == 0 {
            return Some(1.0);
        }
        Some((self.downloaded as f64 / total as f64).min(1.0))
    }

    /// Seconds left at the current speed.
    pub fn eta_secs(&self) -> Option<u64> {
        let total = self.total?;
        if self.speed_bps == 0 {
            return None;
        }
        Some(
            total
                .saturating_sub(self.downloaded)
                .div_ceil(self.speed_bps),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_math() {
        let mut s = Segment::new(100, 199);
        assert_eq!(s.len(), 100);
        assert_eq!(s.range_header(), "bytes=100-199");
        s.downloaded = 40;
        assert_eq!(s.cursor(), 140);
        assert_eq!(s.remaining(), 60);
        assert_eq!(s.range_header(), "bytes=140-199");
        assert!(!s.is_done());
        s.downloaded = 100;
        assert!(s.is_done());
    }

    #[test]
    fn single_byte_segment() {
        let s = Segment::new(0, 0);
        assert_eq!(s.len(), 1);
        assert_eq!(s.range_header(), "bytes=0-0");
    }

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

    #[test]
    fn progress_fraction_and_eta() {
        let p = Progress {
            job: JobId::new(),
            downloaded: 250,
            total: Some(1000),
            speed_bps: 100,
            connections: 8,
        };
        assert_eq!(p.fraction(), Some(0.25));
        assert_eq!(p.eta_secs(), Some(8)); // 750 / 100 rounded up

        let unknown = Progress { total: None, ..p };
        assert_eq!(unknown.fraction(), None);
        assert_eq!(unknown.eta_secs(), None);

        let stalled = Progress { speed_bps: 0, ..p };
        assert_eq!(stalled.eta_secs(), None);

        let empty = Progress {
            total: Some(0),
            downloaded: 0,
            ..p
        };
        assert_eq!(empty.fraction(), Some(1.0));
    }
}
