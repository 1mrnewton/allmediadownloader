//! What a stopped download leaves in the database to go on from.

use allmedia_assemble::ResumeRecord;
use allmedia_engine::ResumeState;
use serde::{Deserialize, Serialize};

/// How far a download is. The store keeps it as text in its `resume`
/// column.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Saved {
    /// One file, in the engine's own form. That is what every version of
    /// the app has written, so it has no name around it.
    File(ResumeState),
    /// Parts in a work folder: `{"assembly": …}`.
    Parts(ResumeRecord),
}

/// The stored form of [`Saved::Parts`].
#[derive(Serialize, Deserialize)]
struct Assembly<T> {
    assembly: T,
}

impl Saved {
    pub(crate) fn read(text: &str) -> serde_json::Result<Self> {
        if let Ok(parts) = serde_json::from_str::<Assembly<ResumeRecord>>(text) {
            return Ok(Self::Parts(parts.assembly));
        }
        serde_json::from_str(text).map(Self::File)
    }

    /// `None` if it can't be written, which is as good as nothing saved.
    pub(crate) fn to_json(&self) -> Option<String> {
        match self {
            Self::File(state) => serde_json::to_string(state),
            Self::Parts(record) => serde_json::to_string(&Assembly { assembly: record }),
        }
        .ok()
    }

    /// Bytes on disk.
    pub(crate) fn downloaded(&self) -> u64 {
        match self {
            Self::File(state) => state.downloaded(),
            Self::Parts(record) => record.downloaded(),
        }
    }

    /// The size of the whole download, if this says so.
    pub(crate) fn total(&self) -> Option<u64> {
        match self {
            Self::File(state) => Some(state.total),
            Self::Parts(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_file_and_parts_are_told_apart_and_read_back() {
        // As the app wrote it before it could join parts.
        let file = r#"{"total":100,"etag":"\"a\"","last_modified":null,
            "segments":[{"start":0,"end":100,"downloaded":40}]}"#;
        let saved = Saved::read(file).unwrap();
        assert!(matches!(saved, Saved::File(_)), "{saved:?}");
        assert_eq!((saved.downloaded(), saved.total()), (40, Some(100)));
        assert_eq!(Saved::read(&saved.to_json().unwrap()).unwrap(), saved);

        let parts = r#"{"assembly":{"version":1,"parts":[
            {"shape":"file","saved":{"complete":{"bytes":7}}},
            {"shape":"file","saved":"nothing"}]}}"#;
        let saved = Saved::read(parts).unwrap();
        assert!(matches!(saved, Saved::Parts(_)), "{saved:?}");
        assert_eq!((saved.downloaded(), saved.total()), (7, None));
        assert_eq!(Saved::read(&saved.to_json().unwrap()).unwrap(), saved);

        assert!(Saved::read("{}").is_err());
    }
}
