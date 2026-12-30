//! Whether another link leads to the file that a partial download is of.
//!
//! A download that goes on with a link of its own source finds that out by
//! itself, and starts over if the file is another one. Whoever has a link from
//! somewhere else wants to know before that, so that nothing is lost.

use std::{fs::File, io, path::Path};

use allmedia_net::{NetError, StatusCode};

use crate::{
    Engine, EngineError, ProbeInfo, ResumeState, Source,
    file::read_exact_at,
    probe::{self, Target},
};

/// The most bytes that are compared at one place.
const SAMPLE: u64 = 64 * 1024;
/// At how many places, in as many segments.
const SAMPLES: usize = 2;

/// Whether what a server says fits a [`ResumeState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameFile {
    /// The size, and an ETag or a date too.
    Yes,
    /// A resume with this answer would start over.
    No,
    /// The size alone: there is no ETag and no date that both have.
    /// [`Engine::has_the_bytes`] compares what is in the files.
    Unsure,
}

impl ResumeState {
    /// Whether a download that resumes from this goes on with the file that
    /// `info` is about.
    pub fn is_of(&self, info: &ProbeInfo) -> SameFile {
        let both =
            |ours: &Option<String>, theirs: &Option<String>| ours.is_some() && theirs.is_some();
        if !self.matches(info) {
            SameFile::No
        } else if both(&self.etag, &info.etag) || both(&self.last_modified, &info.last_modified) {
            SameFile::Yes
        } else {
            SameFile::Unsure
        }
    }
}

impl Engine {
    /// Whether the file behind `source`, which `info` is about, has some of
    /// the bytes that `state` says are in the partial file at `part`. Asks for
    /// up to 64 KiB each from two places, the last ones that were written of
    /// the two segments that have most.
    ///
    /// `false` if there is nothing to compare, and if the server sends no
    /// ranges.
    pub async fn has_the_bytes(
        &self,
        source: &dyn Source,
        info: &ProbeInfo,
        state: &ResumeState,
        part: &Path,
    ) -> Result<bool, EngineError> {
        let places = places(state);
        if places.is_empty() || !info.segmentable() {
            return Ok(false);
        }
        let request = source.request().await?;
        for (start, len) in places {
            let part = part.to_owned();
            let ours = tokio::task::spawn_blocking(move || {
                let mut bytes = vec![0; usize::try_from(len).unwrap_or_default()];
                read_exact_at(&File::open(part)?, &mut bytes, start)?;
                Ok::<_, io::Error>(bytes)
            });
            let ours = ours.await.unwrap_or_else(|e| Err(io::Error::other(e)));
            let ours = ours?;
            let to = Target {
                url: &info.url,
                left_origin: info.left_origin,
                cookies: &info.cookies,
            };
            let range = format!("bytes={start}-{}", start + len - 1);
            let (ask, options) = probe::build(&self.net, &request, to, Some(&range));
            let ask = ask.build().map_err(NetError::from)?;
            let mut answer = self.net.send_with(ask, &options).await?;
            if answer.status() != StatusCode::PARTIAL_CONTENT {
                return Ok(false);
            }
            let mut left = &*ours;
            while !left.is_empty() {
                // One that ends early lacks some of them.
                let Some(theirs) = answer.chunk().await? else {
                    return Ok(false);
                };
                let theirs = &theirs[..theirs.len().min(left.len())];
                match left.strip_prefix(theirs) {
                    Some(rest) => left = rest,
                    None => return Ok(false),
                }
            }
        }
        Ok(true)
    }
}

/// Where to compare: the first byte and how many.
fn places(state: &ResumeState) -> Vec<(u64, u64)> {
    let mut written: Vec<_> = state.segments.iter().filter(|s| s.downloaded > 0).collect();
    written.sort_by_key(|segment| std::cmp::Reverse(segment.downloaded));
    let last_of = |segment: &&crate::Segment| {
        let len = segment.downloaded.min(SAMPLE);
        (segment.start + segment.downloaded - len, len)
    };
    written.iter().take(SAMPLES).map(last_of).collect()
}
