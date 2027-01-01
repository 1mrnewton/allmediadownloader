//! Where a download writes to, and what is there of it as it begins.

use std::{
    io,
    path::{Path, PathBuf},
};

use tracing::{info, warn};

#[cfg(doc)]
use super::run;
use super::{DownloadRequest, ResumeState, shared::Shared};
use crate::{
    EngineError, ProbeInfo,
    file::{PartFile, create_beside},
    marks::Found,
};

/// Where a download writes to, and what is there of it already.
pub(super) struct Partial {
    /// What [`DownloadRequest::part_path`] says.
    asked: PathBuf,
    pub(super) path: PathBuf,
    /// The state that `path` has the bytes of, if the download goes on with
    /// them.
    pub(super) resumed: Option<ResumeState>,
    /// The file at `path`, locked, if it was opened to look at those bytes, or
    /// made. So nobody has changed them since.
    pub(super) file: Option<PartFile>,
}

impl Partial {
    /// Looks whether the partial file is what the request's state says. If
    /// it is another file, there is a new one beside it from here on. If
    /// another download is writing to it, that is an error. `None`: cancelled.
    pub(super) async fn find(
        request: &DownloadRequest,
        info: &ProbeInfo,
        shared: &Shared,
    ) -> Result<Option<Self>, EngineError> {
        let asked = request.part_path();
        let Some(state) = request.resume.clone() else {
            return Ok(Some(Self {
                path: asked.clone(),
                asked,
                resumed: None,
                file: None,
            }));
        };
        let path = state.part_path(&asked);
        let look = {
            let (state, path) = (state.clone(), path.clone());
            move || {
                let file = PartFile::open_existing(&path)?;
                let known_by = state.known_by();
                let found = match &file {
                    Some(file) => known_by.look_into(file.contents(), state.total)?,
                    // It isn't there, or can only be read.
                    None => known_by.look(&path, state.total)?,
                };
                Ok::<_, EngineError>((file, found))
            }
        };
        // This reads some megabytes.
        let looked = shared.unless_cancelled(tokio::task::spawn_blocking(look));
        let Some(looked) = looked.await else {
            return Ok(None);
        };
        let (file, found) = looked.map_err(io::Error::other)??;
        let resumed = match found {
            Found::Own if state.matches(info) => Some(state),
            Found::Own => {
                info!("file changed on the server since the pause; starting over");
                None
            }
            Found::Nothing | Found::Spoilt => {
                warn!(
                    path = %path.display(),
                    "partial file is missing or was cut short; starting over"
                );
                None
            }
            Found::Anothers => {
                let from = asked.clone();
                let create = tokio::task::spawn_blocking(move || create_beside(&from));
                let new = create.await.map_err(io::Error::other)??;
                warn!(
                    path = %path.display(),
                    new = %new.path().display(),
                    "partial file is another one or was changed; leaving it alone and starting over"
                );
                return Ok(Some(Self {
                    asked,
                    path: new.path().to_owned(),
                    resumed: None,
                    // The one before is of no concern to this download.
                    file: Some(new),
                }));
            }
        };
        Ok(Some(Self {
            asked,
            path,
            resumed,
            file,
        }))
    }

    /// See [`ResumeState::partial`].
    pub(super) fn beside(&self) -> Option<String> {
        let is_beside = self.path != self.asked;
        let name = self.path.file_name().filter(|_| is_beside)?;
        Some(name.to_string_lossy().into_owned())
    }
}

/// Opens and locks the partial file at `path`, or makes it. So this is waited
/// for also by a download that is cancelled.
pub(super) async fn open_part_file(path: &Path) -> Result<PartFile, EngineError> {
    let path = path.to_owned();
    let opened = tokio::task::spawn_blocking(move || PartFile::open(&path)).await;
    opened.map_err(io::Error::other)?
}

/// Whether something is at `path`, also a link that leads nowhere.
pub(super) async fn is_there(path: &Path) -> bool {
    let path = path.to_owned();
    let look = move || std::fs::symlink_metadata(path).is_ok();
    tokio::task::spawn_blocking(look).await.unwrap_or(false)
}

/// Drops what was written: a paused download that can't be resumed has no use
/// for it. A `reserved` file stays, empty, because it is what keeps the path
/// for this download.
///
/// Does nothing if the download was cancelled. What happens to the file then is
/// up to [`run`], which needs it open for that.
pub(super) fn discard(shared: &Shared, held: &mut Option<PartFile>, reserved: bool) {
    if shared.is_cancelled() {
        return;
    }
    if !reserved {
        if let Some(file) = held.take() {
            file.delete();
        }
    } else if let Some(file) = held {
        // If this fails, what was written stays on disk until the next run
        // truncates the file. No reason to fail the pause. It does fail on
        // a full APFS disk, which has no room to note the new length. Only
        // deleting works there, but that would give a reserved path away.
        let _ = file.clear();
    }
}
