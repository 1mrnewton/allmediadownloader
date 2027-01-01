use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Stable identifier for a download job.
///
/// Uses UUIDv7, so ids sort by creation time. The store and the UI rely on that
/// for a cheap "newest first" ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(Uuid);

impl JobId {
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }

    pub fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Uuid> for JobId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl std::str::FromStr for JobId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self)
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Stable identifier for a queue. The main one has [`QueueId::MAIN`], which is
/// also the default; every other one is made by [`QueueId::new_id`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct QueueId(Uuid);

impl QueueId {
    /// The queue that always exists.
    pub const MAIN: Self = Self(Uuid::nil());

    /// The id of a new queue, which no other one has.
    pub fn new_id() -> Self {
        Self(Uuid::now_v7())
    }

    pub fn is_main(&self) -> bool {
        *self == Self::MAIN
    }
}

impl std::str::FromStr for QueueId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self)
    }
}

impl fmt::Display for QueueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_time_ordered() {
        let a = JobId::new();
        let b = JobId::new();
        assert_ne!(a, b);
        assert!(a < b, "v7 ids created later must sort later");
    }

    #[test]
    fn display_and_parse_roundtrip() {
        let id = JobId::new();
        assert_eq!(id.to_string().parse::<JobId>().unwrap(), id);
        assert!("not-a-uuid".parse::<JobId>().is_err());
    }

    #[test]
    fn a_new_queue_is_never_the_main_one() {
        let id = QueueId::new_id();
        assert!(!id.is_main());
        assert_eq!(id.to_string().parse::<QueueId>().unwrap(), id);
        assert_eq!(QueueId::default(), QueueId::MAIN);
        let main = QueueId::MAIN.to_string().parse::<QueueId>();
        assert!(main.unwrap().is_main());
    }

    #[test]
    fn serializes_as_bare_uuid_string() {
        let id = JobId::new();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{id}\""));
    }
}
