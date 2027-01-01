//! The end of a download: the complete file is checked and gets its name.

use std::path::PathBuf;

#[cfg(doc)]
use super::DownloadOptions;
use super::DownloadRequest;
#[cfg(doc)]
use super::partial::Partial;
use crate::{EngineError, Packing, file::PartFile, room};

/// Gives the complete `file`, which is synced, its name, and returns that.
/// `held` has the file for as long as it has a use for it.
pub(super) async fn finish(
    request: &DownloadRequest,
    file: PartFile,
    held: &mut Option<PartFile>,
    packed: Option<Packing>,
) -> Result<PathBuf, EngineError> {
    let part_path = file.path().to_owned();
    let (dest, replace) = saved_as(request, packed);
    if let Some(check) = request.options.check.clone() {
        file.check(check).await?;
    }
    // Not every system moves an open file.
    *held = None;
    // See [`Partial::beside`].
    let is_beside = part_path != request.part_path();
    let named = file.finish(dest, replace, is_beside).await;
    named.map_err(|e| match e {
        // Also a new name takes a little space.
        EngineError::Io(e) => room::write_error(e, &part_path, 0),
        e => e,
    })
}

/// Where the file goes, and whether it may replace one there. If the server
/// packed it, that is a name that says so. What [`DownloadOptions::replace`]
/// allows is about the name that was asked for, and not about this one.
fn saved_as(request: &DownloadRequest, packed: Option<Packing>) -> (PathBuf, bool) {
    let dest = match packed {
        Some(packed) => packed.dest(&request.dest),
        None => request.dest.clone(),
    };
    let replace = request.options.replace && dest == request.dest;
    (dest, replace)
}
