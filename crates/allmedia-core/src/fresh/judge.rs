//! Whether a link leads to the file of a job that waits for one.

use std::path::PathBuf;

use allmedia_engine::{Engine, EngineError, ProbeInfo, SameFile, SourceRequest, UrlSource};
use allmedia_net::Url;
use allmedia_store::{JobId, JobRecord};

use super::Near;
use crate::{
    Failure, caught,
    media::{Download, Facts, Media, Plan},
    meta::{FormatPick, JobMeta},
    naming::{name_from_path, part_path},
    saved::Saved,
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
    /// The partial file.
    part: Option<PathBuf>,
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
        let looked = media.resolve(&self.link, plan, false).await;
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
            Ok(Download::Parts { .. }) => {
                let is_stream = !matches!(job.saved, Some(Saved::File(_)));
                let length = looked.facts.and_then(|facts| facts.duration_ms);
                match is_stream && (job.is_long(length) || job.has_path(&self.link.url)) {
                    true => Verdict::Same,
                    false => other,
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
            part: rec.dest.as_deref().map(part_path),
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
            SameFile::Unsure => match (has_name(), state.filter(|_| has_bytes), &self.part) {
                ((None, false), ..) => false,
                (_, None, _) => true,
                (_, Some(state), Some(part)) => {
                    let source = UrlSource(link.clone());
                    let has = engine.has_the_bytes(&source, info, state, part).await;
                    has.unwrap_or(false)
                }
                (_, Some(_), None) => false,
            },
        };
        if is_same { Verdict::Same } else { other }
    }

    /// Whether `facts` are of a media with the format that the job has.
    fn is_format(&self, facts: &Facts) -> bool {
        self.format.is_some() && self.format == facts.format
    }

    /// Whether a media of this length is the job's. Other videos of the site can
    /// be as long, but hardly one on the job's own page.
    fn is_long(&self, duration_ms: Option<u64>) -> bool {
        let both = self.duration_ms.zip(duration_ms);
        let both = both.filter(|_| self.near != Some(Near::Host));
        both.is_some_and(|(ours, theirs)| ours.abs_diff(theirs) <= SAME_LENGTH_MS)
    }

    /// Whether `link` is the job's old one but for its query, where most
    /// servers have the part that expires.
    fn has_path(&self, link: &Url) -> bool {
        let is_path = |old: &Url| old.host() == link.host() && old.path() == link.path();
        self.link.as_ref().is_some_and(is_path)
    }
}
