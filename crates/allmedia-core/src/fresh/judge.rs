//! Whether a link leads to the file of a job that waits for one.

use std::{path::PathBuf, sync::Arc};

use allmedia_assemble::InWork;
use allmedia_engine::{Engine, EngineError, ProbeInfo, SameFile, SourceRequest, UrlSource};
use allmedia_net::Url;
use allmedia_store::{JobId, JobRecord};
use tokio::sync::watch;

use super::Near;
use crate::{
    DiskProblem, Failure, caught,
    media::{Download, Facts, Media, Part, Plan},
    meta::{FormatPick, JobMeta},
    naming::{name_from_path, part_path, work_path},
    saved::{self, OnDisk, Saved},
    source::PageLinks,
    task,
};

/// How far two statements about the length of one media may be apart. A page
/// has it in whole seconds, and its stream adds up its pieces.
const SAME_LENGTH_MS: u64 = 1000;

/// What a link turned out to be for a job.
#[derive(Debug)]
pub(crate) enum Verdict {
    Same,
    /// Another file, or nobody can tell that it is the same.
    Another {
        found: Option<u64>,
        wanted: Option<u64>,
    },
    /// The link led to nothing.
    Failed(Failure),
}

impl From<EngineError> for Verdict {
    fn from(e: EngineError) -> Self {
        Self::Failed(e.into())
    }
}

/// What is known of the file of a job that waits for a link.
pub(crate) struct Wanted {
    pub(crate) id: JobId,
    link: Option<Url>,
    saved: Option<Saved>,
    total: Option<u64>,
    /// Where the file goes. What there is of it is beside that.
    dest: Option<PathBuf>,
    /// What the file is called, and was to be called.
    names: Vec<String>,
    /// How to look for the media that the job is, if it is one.
    media: Option<(Media, Plan)>,
    format: Option<FormatPick>,
    duration_ms: Option<u64>,
    /// How near the page of the link is to the job's. `None`: the user has
    /// chosen the job for this link.
    near: Option<Near>,
}

/// A link that is looked at. Its server is asked once, for however many jobs.
pub(crate) struct Look {
    engine: Engine,
    link: SourceRequest,
    probe: Option<ProbeInfo>,
}

impl Look {
    pub(crate) fn new(engine: Engine, link: SourceRequest) -> Self {
        Self {
            engine,
            link,
            probe: None,
        }
    }

    /// Of `jobs`, those whose file the link leads to.
    pub(crate) async fn all_of(mut self, jobs: Vec<Wanted>) -> Vec<JobId> {
        let mut same = Vec::new();
        for job in jobs {
            if matches!(self.is_for(&job).await, Verdict::Same) {
                same.push(job.id);
            }
        }
        same
    }

    pub(crate) async fn is_for(&mut self, job: &Wanted) -> Verdict {
        let Some((media, plan)) = &job.media else {
            let info = match self.probe.take() {
                Some(info) => info,
                None => match self.engine.probe(&UrlSource(self.link.clone())).await {
                    Ok(info) => info,
                    Err(e) => return e.into(),
                },
            };
            let verdict = job.is_file(&self.engine, &self.link, &info, None).await;
            self.probe = Some(info);
            return verdict;
        };
        // The playlists are read, as they are by a run: it takes what is on
        // disk only for parts that are the same by what those say.
        let looked = media.resolve(&self.link, plan, true).await;
        let other = Verdict::Another {
            found: None,
            wanted: None,
        };
        let is_of_format = looked
            .facts
            .as_ref()
            .is_some_and(|facts| job.is_format(facts));
        match looked.download {
            Err(_) if looked.refused => EngineError::LinkExpired.into(),
            // It is a media, or a page, and not with this format.
            Err(_) if looked.facts.is_some() => other,
            Err(failure) => Verdict::Failed(failure),
            Ok(_) if !is_of_format => other,
            Ok(Download::File { request, name, .. }) => {
                if matches!(job.saved, Some(Saved::Parts(_))) {
                    return other;
                }
                match self.engine.probe(&UrlSource(request.clone())).await {
                    Ok(info) => job.is_file(&self.engine, &request, &info, name).await,
                    Err(e) => e.into(),
                }
            }
            Ok(Download::Parts { parts, .. }) => {
                let length = looked.facts.and_then(|facts| facts.duration_ms);
                match job.are_parts(&self.link, parts, length).await {
                    Ok(true) => Verdict::Same,
                    Ok(false) => other,
                    Err(failure) => Verdict::Failed(failure),
                }
            }
        }
    }
}

impl Wanted {
    pub(crate) fn new(
        rec: &JobRecord,
        meta: &JobMeta,
        media: &Media,
        plan: Plan,
        near: Option<Near>,
    ) -> Self {
        let link = Url::parse(&rec.url).ok();
        let names = [
            rec.filename.clone(),
            meta.wanted_name.clone(),
            link.as_ref().and_then(name_from_path),
        ];
        let is_media = meta.site.is_some();
        Self {
            id: rec.id,
            saved: (rec.resume.as_deref()).and_then(|text| Saved::read(text).ok()),
            total: rec.total,
            dest: rec.dest.clone(),
            names: names.into_iter().flatten().collect(),
            media: is_media.then(|| (caught::for_choice(media.clone(), meta), plan)),
            format: meta.format.clone(),
            duration_ms: meta.duration_ms,
            link,
            near,
        }
    }

    /// Whether the file behind `link`, of which `info` is known and which its
    /// page calls `name`, is the job's.
    async fn is_file(
        &self,
        engine: &Engine,
        link: &SourceRequest,
        info: &ProbeInfo,
        name: Option<String>,
    ) -> Verdict {
        let other = Verdict::Another {
            found: info.total,
            wanted: self.total,
        };
        let state = match &self.saved {
            Some(Saved::Parts(_)) => return other,
            Some(Saved::File(state)) => Some(state),
            None => None,
        };
        let has_bytes = state.is_some_and(|state| state.downloaded() > 0);
        if self.total.is_some_and(|total| info.total != Some(total))
            // It could only be downloaded from the start.
            || (has_bytes && !info.segmentable())
        {
            return other;
        }
        let same = state.map_or(SameFile::Unsure, |state| state.is_of(info));
        let names = [name.as_ref(), Some(&info.filename)];
        let has_name = || {
            let known = |name: &&String| self.names.contains(*name);
            let name = names.into_iter().flatten().find(known);
            (name, self.has_path(&link.url))
        };
        let is_same = match same {
            SameFile::Yes => true,
            SameFile::No => false,
            SameFile::Unsure if self.total.is_none() => match (self.near, has_name()) {
                // Nothing speaks against it, and there is nothing to lose.
                (None, _) => true,
                (Some(near), (name, is_path)) => {
                    let is_name = name.is_some_and(|name| !caught::says_nothing(name));
                    near >= Near::Path && (is_name || is_path)
                }
            },
            SameFile::Unsure => match (has_name(), state.filter(|_| has_bytes), &self.dest) {
                ((None, false), ..) => false,
                (_, None, _) => true,
                (_, Some(state), Some(dest)) => {
                    let (source, part) = (UrlSource(link.clone()), part_path(dest));
                    let has = engine.has_the_bytes(&source, info, state, &part).await;
                    has.unwrap_or(false)
                }
                (_, Some(_), None) => false,
            },
        };
        if is_same { Verdict::Same } else { other }
    }

    /// Whether `parts`, which `link` leads to and which are of a media of this
    /// length, are the job's. Two videos of a site can be equally long, have
    /// links that differ only in their query, and have pieces of the same names.
    /// So once there is something on disk, only its bytes tell.
    async fn are_parts(
        &self,
        link: &SourceRequest,
        parts: Vec<Part>,
        duration_ms: Option<u64>,
    ) -> Result<bool, Failure> {
        let is_long = self.is_long(duration_ms);
        if matches!(self.saved, Some(Saved::File(_))) || is_long == Some(false) {
            return Ok(false);
        }
        Ok(match (self.in_work(link, parts).await?, self.near) {
            (InWork::Same, _) => true,
            (InWork::Another, _) => false,
            // Nothing speaks against it, and there is nothing to lose.
            (InWork::Nothing, None) => true,
            (InWork::Nothing, Some(near)) => {
                near == Near::Page && (is_long == Some(true) || self.has_path(&link.url))
            }
        })
    }

    /// Whether what is on disk of the job is of `parts`.
    async fn in_work(&self, link: &SourceRequest, parts: Vec<Part>) -> Result<InWork, Failure> {
        let (Some((media, plan)), Some(dest)) = (&self.media, &self.dest) else {
            return Ok(InWork::Nothing);
        };
        if let Some(saved) = self.saved.clone().filter(|saved| saved.downloaded() > 0) {
            let (place, id) = (dest.clone(), self.id);
            let look = move || saved.on_disk(&place, id, saved::Look::Content);
            let on_disk = tokio::task::spawn_blocking(look).await;
            // They can come back with their disk.
            if matches!(on_disk, Ok(OnDisk::Away) | Err(_)) {
                let folder = dest.parent().unwrap_or(dest).display();
                let words = format!("the folder {folder} isn't there");
                return Err(Failure::disk(DiskProblem::Other, words));
            }
        }
        let first = parts.iter().map(|part| part.request.clone()).collect();
        let (_go_on, stop) = watch::channel(false);
        let links = PageLinks::new(media.clone(), link.clone(), plan.clone(), first, stop);
        let kit = media.tools().kit().await;
        let parts = task::inputs(self.id, kit, &Arc::new(links), parts)?;
        let stored = match &self.saved {
            Some(Saved::Parts(record)) => Some(record.clone()),
            _ => None,
        };
        let work = work_path(dest, self.id);
        Ok(kit.assembler.holds(&work, &parts, stored).await?)
    }

    /// Whether `facts` are of a media with the format that the job has.
    fn is_format(&self, facts: &Facts) -> bool {
        self.format.is_some() && self.format == facts.format
    }

    /// Whether a media of this length is as long as the job's. `None` if one of
    /// them is not known. Another video can be as long, but none is that is
    /// longer or shorter.
    fn is_long(&self, duration_ms: Option<u64>) -> Option<bool> {
        let (ours, theirs) = self.duration_ms.zip(duration_ms)?;
        Some(ours.abs_diff(theirs) <= SAME_LENGTH_MS)
    }

    /// Whether `link` is the job's old one but for its query, where most
    /// servers have the part that expires.
    fn has_path(&self, link: &Url) -> bool {
        let is_path = |old: &Url| old.host() == link.host() && old.path() == link.path();
        self.link.as_ref().is_some_and(is_path)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn wanted(link: &str) -> Wanted {
        Wanted {
            id: JobId::new(),
            link: Url::parse(link).ok(),
            saved: None,
            total: None,
            dest: None,
            names: Vec::new(),
            media: None,
            format: None,
            duration_ms: None,
            near: None,
        }
    }

    #[test]
    fn only_two_known_lengths_say_something() {
        let mut job = wanted("https://cdn.example/a.m3u8");
        assert_eq!(job.is_long(Some(60_000)), None);
        job.duration_ms = Some(60_000);
        assert_eq!(job.is_long(None), None);
        for (theirs, is_long) in [
            (60_000, true),
            (59_000, true),
            (61_000, true),
            (58_999, false),
            (61_001, false),
            (0, false),
        ] {
            assert_eq!(job.is_long(Some(theirs)), Some(is_long), "{theirs}");
        }
    }

    #[test]
    fn a_link_has_the_path_of_the_old_one_or_not() {
        let job = wanted("https://cdn.example/ep1/index.m3u8?sig=1");
        for (link, has_path) in [
            ("https://cdn.example/ep1/index.m3u8?sig=2", true),
            ("https://cdn.example/ep1/index.m3u8", true),
            ("https://cdn.example/ep2/index.m3u8?sig=1", false),
            ("https://cdn.example/ep1/", false),
            ("https://cdn.example/EP1/index.m3u8?sig=1", false),
            ("https://other.example/ep1/index.m3u8?sig=1", false),
        ] {
            assert_eq!(job.has_path(&Url::parse(link).unwrap()), has_path, "{link}");
        }
        let nowhere = Wanted { link: None, ..job };
        let link = Url::parse("https://cdn.example/ep1/index.m3u8").unwrap();
        assert!(!nowhere.has_path(&link));
    }

    #[test]
    fn a_format_that_is_not_known_is_not_the_same() {
        let pick = |ids: &[&str]| FormatPick {
            ids: ids.iter().map(|id| (*id).into()).collect(),
            label: "1080p mp4".into(),
        };
        let of = |format| Facts {
            format,
            ..Facts::default()
        };
        let mut job = wanted("https://cdn.example/a.mpd");
        assert!(!job.is_format(&of(None)), "neither is known");
        assert!(!job.is_format(&of(Some(pick(&["1"])))));
        job.format = Some(pick(&["1", "a"]));
        assert!(job.is_format(&of(Some(pick(&["1", "a"])))));
        for other in [None, Some(pick(&["1"])), Some(pick(&["2", "a"]))] {
            assert!(!job.is_format(&of(other.clone())), "{other:?}");
        }
    }
}
