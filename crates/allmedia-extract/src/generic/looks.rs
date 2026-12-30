//! Whether the file a page offers first is there at all.
//!
//! A `<video>` can have several sources, and a browser that gets no answer for
//! one plays the next. So a page can be all right for everybody who opens it
//! although its first link is dead, and a download would take just that one.

use std::{collections::HashMap, time::Duration};

use allmedia_net::{NetError, shown};
use allmedia_types::{Format, Protocol};
use tracing::debug;
use url::{Origin, Url};

use super::page::Video;
use crate::{
    ExtractCx, ExtractError,
    select::{DEFAULT_SELECTOR, Selection, Selector},
};

/// The most files looked at for one page. It is their servers that are kept
/// busy, and the user who waits.
const MAX_LOOKS: usize = 16;

/// How long to wait for the answer about one file. A server that takes longer
/// is slow, and not without the file.
const PATIENCE: Duration = Duration::from_secs(10);

/// What is known of the files of one page.
pub(super) struct Looks {
    left: usize,
    is_dead: HashMap<Url, bool>,
    /// The same for all files of a server: nobody answers for it, or it gave no
    /// useful answer and is not asked again.
    servers: HashMap<Origin, bool>,
}

impl Default for Looks {
    fn default() -> Self {
        Self {
            left: MAX_LOOKS,
            is_dead: HashMap::new(),
            servers: HashMap::new(),
        }
    }
}

impl Looks {
    /// Takes out the files of a video that are not there, as long as there is
    /// another in their place.
    ///
    /// Only the file that would be downloaded is looked at, and the next one
    /// only when that is gone. The last one is not looked at: there is nothing
    /// to offer instead, and the download itself says what is wrong with it.
    pub(super) async fn drop_dead_files(
        &mut self,
        cx: &ExtractCx,
        headers: &[(&str, &str)],
        video: &mut Video,
    ) {
        let Ok(best) = Selector::parse(DEFAULT_SELECTOR) else {
            return;
        };
        while let Some(url) = self.next(&best, video) {
            let is_dead = self.look(cx, headers, &url).await;
            if is_dead {
                debug!(url = %shown(&url), "a file that is not there, so not offered");
                video.formats.retain(|format| format.url != url);
            }
            self.is_dead.insert(url, is_dead);
        }
    }

    /// The file that would be downloaded, if it is not known whether it is
    /// there and another could take its place.
    fn next(&self, best: &Selector, video: &Video) -> Option<Url> {
        let formats = &video.formats;
        let picked = match best.select(formats, video.duration_ms)? {
            Selection::Single(one) => [Some(one), None],
            Selection::Merge { video, audio } => [Some(video), Some(audio)],
        };
        let is_open = |file: &&Format| {
            file.protocol == Protocol::Http
                && self.is_dead.get(&file.url) != Some(&false)
                && has_other(formats, file)
        };
        let next = picked.into_iter().flatten().find(is_open)?;
        Some(next.url.clone())
    }

    async fn look(&mut self, cx: &ExtractCx, headers: &[(&str, &str)], url: &Url) -> bool {
        if let Some(known) = self.is_dead.get(url) {
            return *known;
        }
        if let Some(known) = self.servers.get(&url.origin()) {
            return *known;
        }
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        // One byte of it: some servers answer a HEAD with an error for a file
        // that they have.
        let headers = [headers, &[("Range", "bytes=0-0")]].concat();
        let reply = tokio::time::timeout(PATIENCE, cx.get(url, &headers)).await;
        let is_dead = match &reply {
            Ok(Ok(_)) => return false,
            Ok(Err(error)) if is_gone(error) => return true,
            Ok(Err(error)) => is_dead(error),
            Err(_) => false,
        };
        self.servers.insert(url.origin(), is_dead);
        is_dead
    }
}

/// Whether another format could be taken instead of this one: a picture for a
/// picture, and a sound for a sound.
pub(super) fn has_other(formats: &[Format], than: &Format) -> bool {
    let has_video = than.kind.has_video();
    let mut others = formats.iter().filter(|format| format.url != than.url);
    others.any(|format| format.kind.has_video() == has_video)
}

/// Whether this says that there is nothing at a link: the server knows of no
/// such file, or there is no server. A refusal, and a failure that can be over
/// in a moment, do not say it.
pub(super) fn is_dead(error: &ExtractError) -> bool {
    match error.reason() {
        // Its name is not known, or nothing answers at its address. A proxy
        // that can't be reached says nothing about that.
        ExtractError::Net(e @ NetError::Transport(cause)) => {
            e.unreached().is_some() && !cause.is_timeout()
        }
        _ => is_gone(error),
    }
}

fn is_gone(error: &ExtractError) -> bool {
    matches!(error.http_status(), Some(404 | 410))
}
