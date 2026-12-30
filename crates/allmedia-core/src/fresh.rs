//! A download goes on with a fresh link after its own has expired.
//!
//! Many servers make links that work for a while, or for one login. Of a
//! supported site a new one is found on the job's page (`source`). For every
//! other the browser has to make it: the user asks for one
//! ([`crate::CoreHandle::wait_for_fresh_link`]), the app opens the page that
//! the link was caught on, the user presses the download there again, and the
//! browser hands over what comes, as always. The job that waits takes it, and
//! no second one is added. Or the user pastes a link
//! ([`crate::CoreHandle::use_link`]).
//!
//! ## Which job a link is for
//!
//! 1. **The page.** The link comes from the page that was opened: the same
//!    address, or another one on the same host, because many pages change their
//!    address with every visit. How [`Near`] it is counts below.
//! 2. **The file** (`judge`). What the server says of the link has to fit what
//!    is known of the job's file:
//!    - the size is the same;
//!    - an ETag or a date that both have is the same. That is the rule by
//!      which a download is resumed, so one that is taken for the same here
//!      doesn't start over then. A server that sends another ETag for the same
//!      file loses by this: the link becomes a download of its own;
//!    - where there is neither, the name is the same, and so are some of the
//!      bytes that the job has on disk already;
//!    - a job that has never heard a size has nothing on disk. For it the name
//!      decides, if that says something, and the address of the page may only
//!      differ in its query;
//!    - of a media the format is the same.
//! 3. **The stream.** A media that comes in parts, such as an HLS or DASH
//!    stream, has no size and no ETag, and two videos of one site often have
//!    pieces of the same names. So for these:
//!    - two lengths that are known and differ are of two videos;
//!    - what the job has on disk has to be in the stream: all of its pieces are
//!      listed there, at the same places, and of two of them the server has the
//!      same bytes ([`allmedia_assemble::Assembler::holds`]). Then neither the
//!      page nor the link matters. Neither do they help where the bytes differ;
//!    - a job with nothing on disk, or only what many videos begin with, takes a
//!      link from the very page that was opened, if the length is the same or
//!      the link differs only in its query. It can get another video of that
//!      page then, but a whole one.
//! 4. **The one asked last**, of several that a link fits.
//!
//! What can't be found out in [`LONGEST_LOOK`] fits nothing. Then the link is
//! an ordinary download, and the jobs go on waiting.
//!
//! A link that the user pastes has to fit in the same way, but for its page.
//! With nothing on disk that speaks against it, it is taken.
//!
//! ## What keeps two files apart
//!
//! Of a job that is a single file, the engine compares every answer with the
//! file it has while the job runs, and starts over if it is another one. A
//! stream has no such guard: its pieces are known by their names and by the job
//! they are for. What is found out here, before the job gets the link, is all
//! there is.

mod judge;

use std::{collections::HashMap, time::Duration};

use allmedia_extract::{Extractor, Generic};
use allmedia_net::Url;
use allmedia_store::{JobId, JobRecord, JobState};
use tokio::sync::oneshot;

pub(crate) use judge::{Look, Verdict, Wanted};

use crate::{
    Batch, CaughtPage, CoreError, FailureFacts, FailureKind, caught, meta::JobMeta,
    torrents::asked::Adding,
};

/// How long a job waits for its link, in seconds.
pub(crate) const LONGEST_WAIT: i64 = 30 * 60;

/// How long whoever adds a link waits for the servers to say whether it is for
/// a job that waits. The browser's helper gives up after 15 seconds.
pub(crate) const LONGEST_LOOK: Duration = Duration::from_secs(6);

/// What can be done about the link of a job that has expired, or that its
/// server refuses ([`crate::JobDetails::fresh_link`]).
///
/// New facts are added here as fields, so it is built elsewhere only through
/// [`Default`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FreshLink {
    /// The page that the link was caught on can be opened to get another one
    /// there: [`crate::CoreHandle::wait_for_fresh_link`] works. If not, there
    /// is only [`crate::CoreHandle::use_link`], which always works.
    pub has_page: bool,
    /// The job waits for the link that the user gets on that page. This ends
    /// after half an hour, when the job gets its link, is resumed or removed,
    /// and with the core.
    pub is_awaited: bool,
}

/// What [`crate::CoreHandle::add_or_go_on`] did with a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Added {
    pub id: JobId,
    /// The job was there already and waited for this link. It goes on with it.
    pub goes_on: bool,
}

/// What a job knows of its link beside what is saved.
#[derive(Debug, Default)]
pub(crate) struct OfJob {
    /// Its link had expired or was refused when it was last asked. It is kept
    /// for a job that was tried again and paused before there was an answer.
    was_refused: bool,
    waits: Option<Waits>,
}

/// The mark of a job that waits for a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Waits {
    /// When it was asked for, in Unix seconds.
    since: i64,
    /// Which of the questions it is, for the one asked last goes first.
    number: u64,
}

impl Waits {
    /// Also when the clock was set back meanwhile: nobody knows then how long
    /// ago it was.
    fn is_over(self, now: i64) -> bool {
        !(0..LONGEST_WAIT).contains(&(now - self.since))
    }
}

impl OfJob {
    pub(crate) fn wait(&mut self, now: i64, number: u64) {
        self.waits = Some(Waits { since: now, number });
    }

    /// The number of the question, if the job waits for its answer.
    pub(crate) fn waits(&self, now: i64) -> Option<u64> {
        let waits = self.waits.filter(|waits| !waits.is_over(now));
        waits.map(|waits| waits.number)
    }

    /// Takes the mark away if its time is over. `true` if it was there.
    pub(crate) fn end_if_over(&mut self, now: i64) -> bool {
        self.waits.take_if(|waits| waits.is_over(now)).is_some()
    }

    /// The job has another state now.
    pub(crate) fn state_is(&mut self, state: &JobState, meta: &JobMeta) {
        self.waits = None;
        match state {
            JobState::Failed { .. } => {
                self.was_refused = is_about_link(meta.failure, &meta.facts);
            }
            JobState::Downloading | JobState::Completed => self.was_refused = false,
            _ => {}
        }
    }
}

/// Whether a failure says that the link is no good any more, or is not for
/// whoever asks without the login it was made for.
fn is_about_link(kind: Option<FailureKind>, facts: &FailureFacts) -> bool {
    match kind {
        Some(FailureKind::LinkExpired | FailureKind::Refused) => true,
        Some(FailureKind::Server) => matches!(facts.status, Some(401 | 403 | 410)),
        _ => false,
    }
}

/// What can be done about the job's link. `None`: nothing. It works, as far as
/// is known, or fresh ones are found by looking at the job's page again.
pub(crate) fn offer(rec: &JobRecord, meta: &JobMeta, own: &OfJob) -> Option<FreshLink> {
    let is_refused = match rec.state {
        JobState::Failed { .. } => is_about_link(meta.failure, &meta.facts),
        JobState::Paused => own.was_refused && !meta.awaiting_choice,
        _ => false,
    };
    if !is_refused || meta.torrent.is_some() || caught::goes_for_page(meta) {
        return None;
    }
    let is_of_site = (meta.site.as_deref()).is_some_and(|site| site != Generic.id());
    let link = Url::parse(&rec.url).ok()?;
    if is_of_site || caught::has_final_answer(&link) {
        return None;
    }
    let has_page = page_to_open(rec, meta).is_some();
    (has_page || rec.downloaded > 0).then_some(FreshLink {
        has_page,
        is_awaited: own.waits.is_some(),
    })
}

/// The page where the user gets another link. It is never the caught link:
/// what that leads to is known.
pub(crate) fn page_to_open(rec: &JobRecord, meta: &JobMeta) -> Option<Url> {
    let page = caught::page(meta)?;
    let is_the_link = Url::parse(&rec.url).is_ok_and(|link| is_same(&link, &page));
    (!is_the_link && !caught::has_final_answer(&page)).then_some(page)
}

/// How near the page that a link comes from is to the one that was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Near {
    /// On the same host.
    Host,
    /// The same but for its query.
    Path,
    /// The same.
    Page,
}

impl Near {
    /// `None` if the two have nothing to do with each other.
    pub(crate) fn of(opened: &Url, page: &Url) -> Option<Self> {
        if is_same(opened, page) {
            return Some(Self::Page);
        }
        // Many sites send `http` on to `https`, or `www.` to the bare host.
        if host(opened)? != host(page)? {
            return None;
        }
        Some(match opened.path() == page.path() {
            true => Self::Path,
            false => Self::Host,
        })
    }
}

fn host(url: &Url) -> Option<(&str, Option<u16>)> {
    Some((url.host_str()?.trim_start_matches("www."), url.port()))
}

/// Whether two links are the same but for what is behind a `#`, which no
/// server gets.
fn is_same(a: &Url, b: &Url) -> bool {
    let bare = |url: &Url| {
        let mut url = url.clone();
        url.set_fragment(None);
        url
    };
    bare(a) == bare(b)
}

/// Links that are to be added, and who waits for the answer.
pub(crate) enum Adds {
    One(Box<Adding>, oneshot::Sender<Result<Added, CoreError>>),
    Many(Vec<Adding>, oneshot::Sender<Batch>),
}

impl Adds {
    pub(crate) fn requests(&self) -> &[Adding] {
        match self {
            Self::One(one, _) => std::slice::from_ref(one),
            Self::Many(many, _) => many,
        }
    }
}

/// The jobs that a link fits, by its place among the links that are added. The
/// one that was asked last comes first.
pub(crate) type Found = HashMap<usize, Vec<JobId>>;

/// What a job goes on with.
pub(crate) struct NewLink {
    pub(crate) url: Url,
    pub(crate) headers: Vec<(String, String)>,
    /// `None` if the user has pasted it.
    pub(crate) page: Option<CaughtPage>,
}

/// What a look at links has found out, on its way to the actor.
pub(crate) enum Judged {
    Adds(Adds, Found),
    ByHand(Box<ByHand>),
}

/// A link that the user has for a job.
pub(crate) struct ByHand {
    pub(crate) id: JobId,
    pub(crate) link: NewLink,
    pub(crate) verdict: Verdict,
    pub(crate) reply: oneshot::Sender<Result<(), CoreError>>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn a_page_is_near_if_it_can_be_the_one_that_was_opened() {
        let opened = "https://files.example/get/1?t=1";
        for (page, near) in [
            ("https://files.example/get/1?t=1", Some(Near::Page)),
            ("https://files.example/get/1?t=1#top", Some(Near::Page)),
            ("https://files.example/get/1?t=2", Some(Near::Path)),
            ("https://files.example/get/1", Some(Near::Path)),
            ("http://www.files.example/get/1?t=1", Some(Near::Path)),
            ("https://files.example/session/77/1", Some(Near::Host)),
            ("https://files.example:8443/get/1?t=1", None),
            ("https://cdn.files.example/get/1?t=1", None),
            ("https://other.example/get/1?t=1", None),
        ] {
            assert_eq!(Near::of(&url(opened), &url(page)), near, "{page}");
            assert_eq!(Near::of(&url(page), &url(opened)), near, "{page}");
        }
    }

    #[test]
    fn the_mark_ends_after_half_an_hour() {
        let mut job = OfJob::default();
        assert_eq!(job.waits(1000), None);
        job.wait(1000, 7);
        assert_eq!(job.waits(1000), Some(7));
        assert!(!job.end_if_over(1000 + LONGEST_WAIT - 1));
        assert_eq!(job.waits(1000 + LONGEST_WAIT), None);
        assert_eq!(job.waits(999), None, "the clock was set back");
        assert!(job.end_if_over(1000 + LONGEST_WAIT));
        assert!(!job.end_if_over(1000 + LONGEST_WAIT));
    }

    fn failed(url: &str, page: Option<&str>, kind: FailureKind) -> (JobRecord, JobMeta) {
        let mut rec = JobRecord::new(url, "/tmp");
        rec.state = JobState::Failed {
            reason: String::new(),
        };
        let page = page.map(|page| CaughtPage {
            url: page.into(),
            ..CaughtPage::default()
        });
        let meta = JobMeta {
            failure: Some(kind),
            caught: page.and_then(caught::Caught::new),
            ..JobMeta::default()
        };
        (rec, meta)
    }

    #[test]
    fn a_fresh_link_is_offered_where_one_helps() {
        use FailureKind as K;
        let file = "https://cdn.example/a.zip?sig=1";
        let page = Some("https://files.example/get");
        let own = OfJob::default();
        let has_page = |has_page| {
            Some(FreshLink {
                has_page,
                is_awaited: false,
            })
        };
        for (link, page, kind, done, offered) in [
            (file, page, K::LinkExpired, 0, has_page(true)),
            (file, page, K::Refused, 0, has_page(true)),
            (file, page, K::Network, 9, None),
            (file, None, K::LinkExpired, 9, has_page(false)),
            // It has nothing that would be lost.
            (file, None, K::LinkExpired, 0, None),
            // Its page is the link, and leads nowhere else.
            (file, Some(file), K::LinkExpired, 9, has_page(false)),
            (
                file,
                Some("https://www.youtube.com/watch?v=1"),
                K::LinkExpired,
                9,
                has_page(false),
            ),
            (
                "https://r1.googlevideo.com/videoplayback",
                page,
                K::LinkExpired,
                9,
                None,
            ),
            (file, Some("file:///etc/passwd"), K::LinkExpired, 0, None),
        ] {
            let (mut rec, meta) = failed(link, page, kind);
            rec.downloaded = done;
            assert_eq!(
                offer(&rec, &meta, &own),
                offered,
                "{link} {page:?} {kind:?}"
            );
        }

        let (rec, mut meta) = failed(file, page, K::Server);
        for (status, is_offered) in [
            (401, true),
            (403, true),
            (410, true),
            (404, false),
            (500, false),
        ] {
            meta.facts.status = Some(status);
            assert_eq!(offer(&rec, &meta, &own).is_some(), is_offered, "{status}");
        }
        // An extractor finds fresh ones by itself.
        meta.facts.status = Some(403);
        meta.site = Some("dropbox".into());
        assert_eq!(offer(&rec, &meta, &own), None);
        meta.site = Some("generic".into());
        assert_eq!(offer(&rec, &meta, &own), has_page(true));
    }

    #[test]
    fn a_job_that_was_paused_before_it_had_an_answer_still_has_the_old_link() {
        let page = Some("https://files.example/get");
        let (mut rec, mut meta) = failed("https://cdn.example/a", page, FailureKind::LinkExpired);
        let mut own = OfJob::default();
        own.state_is(&rec.state, &meta);
        (meta.failure, rec.state) = (None, JobState::Queued);
        own.state_is(&rec.state, &meta);
        assert_eq!(offer(&rec, &meta, &own), None);
        rec.state = JobState::Paused;
        own.state_is(&rec.state, &meta);
        assert!(offer(&rec, &meta, &own).is_some());
        // The server has answered since.
        own.state_is(&JobState::Downloading, &meta);
        own.state_is(&rec.state, &meta);
        assert_eq!(offer(&rec, &meta, &own), None);
    }
}
