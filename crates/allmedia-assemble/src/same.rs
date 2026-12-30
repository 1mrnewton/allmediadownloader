//! Whether other links lead to the parts that a work folder has.
//!
//! A start with the record of an earlier run takes the parts for the same ones.
//! Whoever has their links from somewhere else asks here first, so that the
//! result is not put together from two videos.

use std::{path::Path, sync::Arc};

use allmedia_engine::{DownloadRequest, EngineError, ResumeState, SameFile, Segment, Source};
use allmedia_stream::{FetchOptions, Held};

use crate::{
    Assembler, Part, PartError, ResumeRecord,
    folder::{self, blocking},
    record::{Saved, recover},
};

/// What a work folder has of some parts: see [`Assembler::holds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InWork {
    /// There is nothing of any part in it, of these or of others, or nothing
    /// that tells: see [`Held::Nothing`].
    Nothing,
    /// What is in it is of these parts, and a start goes on with it.
    Same,
    /// Something in it is of other parts, or a start would give it up.
    Another,
}

impl Assembler {
    /// Looks whether what the work folder has is of `parts`, whose links are
    /// not from where those of the earlier run came from. `stored` is the record
    /// of that run, and the parts have the identity they had then.
    ///
    /// Compares some of what is on disk with what the links lead to: of a
    /// stream as [`allmedia_stream::holds`] does, and of a file as
    /// [`Engine::has_the_bytes`](allmedia_engine::Engine::has_the_bytes) does
    /// where its size and its ETag or date don't tell. A stream with another
    /// number of pieces than the record has is another one too.
    ///
    /// Changes nothing. No assembly may be running in the folder.
    ///
    /// # Errors
    ///
    /// The first part whose link leads to nothing, or whose bytes can't be read.
    pub async fn holds(
        &self,
        work: &Path,
        parts: &[Part],
        stored: Option<ResumeRecord>,
    ) -> Result<InWork, PartError> {
        let folder = work.to_owned();
        let found = blocking(move || recover(&folder, stored)).await;
        let found = found.map_err(EngineError::Io)?;
        let Some(record) = found.filter(|record| record.downloaded() > 0) else {
            return Ok(InWork::Nothing);
        };
        let shapes: Vec<String> = parts.iter().map(Part::shape).collect();
        // A start throws the parts of other shapes away.
        let Some(records) = record.into_parts(&shapes) else {
            return Ok(InWork::Another);
        };
        let mut in_work = InWork::Nothing;
        for (index, (part, record)) in parts.iter().zip(records).enumerate() {
            if record.saved.downloaded() == 0 {
                continue;
            }
            let held = match part {
                Part::Stream { stream, .. } => {
                    let folder = folder::stream(work, index);
                    let held = stream.holds(&folder, FetchOptions::default()).await?;
                    of_stream(held, &record.saved)
                }
                Part::File { source, .. } => {
                    let path = folder::file(work, index);
                    self.has_file(source, &path, record.saved).await?
                }
            };
            match held {
                InWork::Nothing => {}
                InWork::Same => in_work = InWork::Same,
                InWork::Another => return Ok(InWork::Another),
            }
        }
        Ok(in_work)
    }

    /// Whether the file part at `path` is the one of `source`.
    async fn has_file(
        &self,
        source: &Arc<dyn Source>,
        path: &Path,
        saved: Saved,
    ) -> Result<InWork, EngineError> {
        let (state, path) = match saved {
            Saved::File(state) => {
                let asked = DownloadRequest::new(Arc::clone(source), path).part_path();
                let part = state.part_path(&asked);
                let (known, there) = (state.clone(), part.clone());
                if !blocking(move || known.is_in(&there))
                    .await?
                    .unwrap_or(false)
                {
                    // The engine starts over then.
                    return Ok(InWork::Nothing);
                }
                (state, part)
            }
            Saved::Complete { bytes } => (all_of(bytes), path.to_owned()),
            Saved::Nothing | Saved::Stream(_) => return Ok(InWork::Nothing),
        };
        let info = self.engine.probe(&**source).await?;
        let is_same = match state.is_of(&info) {
            SameFile::Yes => true,
            SameFile::No => false,
            SameFile::Unsure => {
                let engine = &self.engine;
                engine
                    .has_the_bytes(&**source, &info, &state, &path)
                    .await?
            }
        };
        Ok(if is_same {
            InWork::Same
        } else {
            InWork::Another
        })
    }
}

/// What a comparison of the pieces says about a stream part that is as far as
/// `saved`.
fn of_stream(held: Held, saved: &Saved) -> InWork {
    match (held, saved) {
        // Two videos may begin with the same pieces, such as a title.
        (Held::Same { pieces }, Saved::Stream(now))
            if now.pieces_total > 0 && now.pieces_total != pieces =>
        {
            InWork::Another
        }
        (Held::Same { .. }, _) => InWork::Same,
        // A complete part is taken as it is, and here nobody can tell what is
        // in its pieces.
        (Held::Nothing, Saved::Complete { .. }) | (Held::Another, _) => InWork::Another,
        (Held::Nothing, _) => InWork::Nothing,
    }
}

/// The state of a download that has all `bytes` of a file. In two segments, so
/// that two places are compared.
fn all_of(bytes: u64) -> ResumeState {
    let half = bytes / 2;
    let segment = |start: u64, end: u64| Segment {
        start,
        end: end.saturating_sub(1),
        downloaded: end - start,
    };
    ResumeState {
        total: bytes,
        segments: vec![segment(0, half), segment(half, bytes)],
        as_sent: true,
        ..ResumeState::default()
    }
}
