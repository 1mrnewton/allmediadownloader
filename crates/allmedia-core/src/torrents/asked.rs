//! What a request says about a torrent. It is read before the request is sent
//! to the actor: a share that is gone can take minutes to say so, and nobody
//! else waits for that.

use std::{io::Read, path::Path, sync::Arc};

use allmedia_torrent::{Magnet, Metainfo};

use super::{MOST_BYTES, TorrentFile, failures};
use crate::{AddRequest, CoreError, Failure};

/// What a request adds, if it is a torrent.
pub(crate) enum Asked {
    Magnet(Box<Magnet>),
    File(Box<Metainfo>),
}

/// A request for the actor, with what is in its torrent file. `None`: it is
/// for something else than a torrent.
pub(crate) struct Adding {
    pub(crate) request: AddRequest,
    pub(crate) torrent: Result<Option<Asked>, CoreError>,
}

impl Adding {
    /// Reads what there is to read. `None` if the runtime is gone.
    pub(crate) async fn all(
        requests: Vec<AddRequest>,
        runtime: &tokio::runtime::Handle,
    ) -> Option<Vec<Self>> {
        let read = |requests: Vec<_>| requests.into_iter().map(Self::read).collect();
        if requests.iter().all(|request| request.torrent.is_none()) {
            return Some(read(requests));
        }
        runtime.spawn_blocking(move || read(requests)).await.ok()
    }

    fn read(request: AddRequest) -> Self {
        let torrent = asked_for(&request);
        Self { request, torrent }
    }
}

/// The tests hand it to the actor themselves.
#[cfg(test)]
impl From<AddRequest> for Adding {
    fn from(request: AddRequest) -> Self {
        Self::read(request)
    }
}

fn asked_for(request: &AddRequest) -> Result<Option<Asked>, CoreError> {
    let bytes = match &request.torrent {
        Some(TorrentFile::Bytes(bytes)) => bytes.clone(),
        Some(TorrentFile::Path(path)) => read(path).map_err(CoreError::Failed)?,
        None => {
            let link = request.url.trim();
            let scheme = link.get(.."magnet:".len());
            if !scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case("magnet:")) {
                return Ok(None);
            }
            let magnet = Magnet::parse(link).map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
            return Ok(Some(Asked::Magnet(Box::new(magnet))));
        }
    };
    let metainfo =
        Metainfo::from_bytes(&bytes).map_err(|e| CoreError::Failed(failures::unreadable(&e)))?;
    Ok(Some(Asked::File(Box::new(metainfo))))
}

fn read(path: &Path) -> Result<Arc<[u8]>, Failure> {
    let unreadable = |e| failures::file_unreadable(path, &e);
    // Before it is opened: a pipe that nobody writes to would wait for ever.
    if !std::fs::metadata(path).map_err(unreadable)?.is_file() {
        return Err(failures::not_a_file(path));
    }
    let limit = u64::try_from(MOST_BYTES).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    let mut file = std::fs::File::open(path)
        .map_err(unreadable)?
        .take(limit + 1);
    file.read_to_end(&mut bytes).map_err(unreadable)?;
    match bytes.len() > MOST_BYTES {
        true => Err(failures::too_large()),
        false => Ok(bytes.into()),
    }
}
