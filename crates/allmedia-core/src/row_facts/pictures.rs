//! The small pictures of the jobs: which to fetch next, and when to try
//! again.
//!
//! [`Thumbs`] fetches one safely and keeps it. Here is the queue in front of
//! it, for a list can have thousands of jobs and each picture is a request.
//! A picture is never worth more than that: nothing here can fail a job, and
//! no job waits for it.

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    time::{Duration, Instant},
};

use allmedia_net::{Net, Url};
use allmedia_store::JobId;
use allmedia_thumbs::{Error, Limits, Thumb, ThumbRequest, Thumbs, is_local};
use tokio::task::{self, AbortHandle, JoinSet};
use tracing::{debug, warn};

use crate::{CoreConfig, Failure, FailureKind, media::link_request};

/// The name of the folder, beside the database.
const FOLDER: &str = "thumbnails";

/// Pictures that are fetched at the same time. As many as [`Thumbs`] does.
const AT_ONCE: usize = 4;

/// Pictures that are told in one step. A whole list can have the same one.
const MOST_AT_ONCE: usize = 50;

/// The most that may wait. A picture that is not among them is asked for when
/// its job runs, or at the next start. The folder has no room for many more:
/// they would push out one another, and be fetched again each time.
const MOST_WAITING: usize = 1000;

/// The wait after a server was not reached. It doubles each time.
const FIRST_PAUSE: Duration = Duration::from_secs(60);

/// How often a picture is tried until the next start.
const MOST_TRIES: u32 = 5;

/// The pictures of one core, and those that are still to be fetched.
#[derive(Debug)]
pub(crate) struct Pictures {
    /// `None` for a core that keeps none.
    thumbs: Option<Thumbs>,
    waiting: VecDeque<Wanted>,
    /// Dropping it ends them.
    tasks: JoinSet<(Url, Result<Option<Thumb>, Error>)>,
    /// Whose they are. One that was ended is in `tasks` a moment longer.
    running: HashMap<task::Id, (Wanted, AbortHandle)>,
    /// Those whose server was not reached, and when to try again.
    later: Vec<(Instant, Wanted)>,
}

#[derive(Debug, Clone, Copy)]
struct Wanted {
    id: JobId,
    tries: u32,
}

/// How an attempt to get a job's picture ended.
#[derive(Debug)]
pub(crate) struct Fetched {
    pub(crate) id: JobId,
    pub(crate) link: Url,
    /// `None`: there is none that can be used. A failure means that it is not
    /// known, and that it is tried again.
    pub(crate) picture: Result<Option<Thumb>, Failure>,
    /// It was here by now, for another job with the same link. So its server
    /// has not said anything.
    pub(crate) was_here: bool,
}

impl Pictures {
    pub(crate) fn open(config: &CoreConfig, net: &Net) -> Self {
        let database = config.database.as_deref().filter(|_| config.pictures);
        let folder = database.and_then(Path::parent).map(|dir| dir.join(FOLDER));
        let thumbs = folder.and_then(|folder| {
            Thumbs::new(net.clone(), folder, Limits::default())
                .inspect_err(|e| warn!("no pictures for the downloads: {e}"))
                .ok()
        });
        Self {
            thumbs,
            waiting: VecDeque::new(),
            tasks: JoinSet::new(),
            running: HashMap::new(),
            later: Vec::new(),
        }
    }

    /// For a look that belongs to no job.
    pub(crate) fn thumbs(&self) -> Option<Thumbs> {
        self.thumbs.clone()
    }

    /// The picture behind `link` if it is here. Asks nobody for it.
    pub(crate) fn cached(&self, link: &str) -> Option<Thumb> {
        let thumbs = self.thumbs.as_ref()?;
        thumbs.cached(&Url::parse(link).ok()?)
    }

    /// Fetches the picture of a job when its turn comes: `soon` for a job
    /// that somebody looks at right now, before all that wait.
    pub(crate) fn want(&mut self, id: JobId, soon: bool) {
        if self.thumbs.is_none() || (!soon && self.waiting.len() >= MOST_WAITING) {
            return;
        }
        self.forget(id);
        let wanted = Wanted { id, tries: 0 };
        if soon {
            self.waiting.push_front(wanted);
            self.waiting.truncate(MOST_WAITING);
        } else {
            self.waiting.push_back(wanted);
        }
    }

    /// The job is gone, or its page has told another link.
    pub(crate) fn forget(&mut self, id: JobId) {
        self.waiting.retain(|wanted| wanted.id != id);
        self.later.retain(|(_, wanted)| wanted.id != id);
        self.running.retain(|_, (wanted, task)| {
            if wanted.id == id {
                task.abort();
            }
            wanted.id != id
        });
    }

    /// The network is back: no reason to wait any longer.
    pub(crate) fn try_again(&mut self) {
        let later = std::mem::take(&mut self.later);
        self.waiting
            .extend(later.into_iter().map(|(_, wanted)| wanted));
    }

    /// Whether [`Pictures::step`] would do nothing.
    pub(crate) fn is_idle(&self) -> bool {
        self.waiting.is_empty() && self.later.is_empty() && self.tasks.is_empty()
    }

    /// Takes what has come and, if it `may_ask`, begins with the next ones.
    /// `request_of` says what to fetch for a job; `None` for one that needs
    /// no picture any more.
    pub(crate) fn step(
        &mut self,
        now: Instant,
        may_ask: bool,
        request_of: impl Fn(JobId) -> Option<ThumbRequest>,
    ) -> Vec<Fetched> {
        let mut come = Vec::new();
        while let Some(ended) = self.tasks.try_join_next_with_id() {
            let (task, answer) = match ended {
                Ok((task, answer)) => (task, Some(answer)),
                Err(e) => {
                    if e.is_panic() {
                        warn!("fetching a picture crashed: {e}");
                    }
                    (e.id(), None)
                }
            };
            let wanted = self.running.remove(&task).map(|(wanted, _)| wanted);
            let Some((wanted, (link, answer))) = wanted.zip(answer) else {
                continue;
            };
            if answer.is_err() {
                self.put_off(wanted, now);
            }
            come.push(Fetched {
                id: wanted.id,
                link,
                picture: answer.map_err(|e| picture_failure(&e)),
                was_here: false,
            });
        }
        if may_ask {
            self.begin(now, request_of, &mut come);
        }
        come
    }

    fn put_off(&mut self, wanted: Wanted, now: Instant) {
        let tries = wanted.tries + 1;
        if tries < MOST_TRIES {
            let due = now + FIRST_PAUSE * 2u32.pow(wanted.tries);
            self.later.push((due, Wanted { tries, ..wanted }));
        }
    }

    fn begin(
        &mut self,
        now: Instant,
        request_of: impl Fn(JobId) -> Option<ThumbRequest>,
        come: &mut Vec<Fetched>,
    ) {
        let Some(thumbs) = &self.thumbs else {
            return;
        };
        let due = self.later.extract_if(.., |(due, _)| *due <= now);
        self.waiting.extend(due.map(|(_, wanted)| wanted));
        while self.tasks.len() < AT_ONCE
            && let Some(wanted) = self.waiting.pop_front()
        {
            let Some(request) = request_of(wanted.id) else {
                continue;
            };
            if let Some(picture) = thumbs.cached(&request.url) {
                come.push(Fetched {
                    id: wanted.id,
                    link: request.url,
                    picture: Ok(Some(picture)),
                    was_here: true,
                });
                // Each is a look at the disk and an event.
                if come.len() >= MOST_AT_ONCE {
                    break;
                }
                continue;
            }
            debug!(id = %wanted.id, "fetching its picture");
            let thumbs = thumbs.clone();
            let task = self.tasks.spawn(async move {
                let link = request.url.clone();
                (link, thumbs.get(request).await)
            });
            self.running.insert(task.id(), (wanted, task));
        }
    }
}

/// The request for the picture at `url` that was found on `page`. `headers` are
/// what the user has for the page: they go to its own origin and to no other.
pub(crate) fn picture_request(url: Url, page: &Url, headers: &[(String, String)]) -> ThumbRequest {
    let headers = match url.origin() == page.origin() {
        true => link_request(page.clone(), headers).headers,
        false => Vec::new(),
    };
    ThumbRequest {
        url,
        headers,
        page_is_local: is_local(page),
    }
}

/// Why it is not known whether there is a picture, like any other failure.
pub(crate) fn picture_failure(e: &Error) -> Failure {
    match e {
        Error::Network(e) => Failure::of_net(e),
        Error::Folder(cause) => Failure::disk((&**cause).into(), e.to_string()),
        _ => Failure::new(FailureKind::Other, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_headers_of_a_link_go_to_its_own_origin_alone() {
        let headers = [
            ("Cookie".to_owned(), "k=1".to_owned()),
            ("Host".to_owned(), "elsewhere.example".to_owned()),
        ];
        let url = |link| Url::parse(link).unwrap();
        let page = url("https://site.example/watch/1");
        let of = |link| picture_request(url(link), &page, &headers);
        let own = of("https://site.example/t.jpg");
        assert_eq!(own.headers, [("Cookie".to_owned(), "k=1".to_owned())]);
        assert!(!own.page_is_local);
        for other in [
            "https://cdn.site.example/t.jpg",
            "http://site.example/t.jpg",
            "https://site.example:8443/t.jpg",
        ] {
            assert_eq!(of(other).headers, [], "{other}");
        }

        let page = url("http://192.168.1.5/watch/1");
        assert!(picture_request(url("http://192.168.1.5/t.jpg"), &page, &[]).page_is_local);
    }

    /// Pictures of `jobs` jobs behind links that nobody answers.
    struct Offline {
        pictures: Pictures,
        jobs: Vec<JobId>,
        now: Instant,
        folder: std::path::PathBuf,
    }

    impl Offline {
        fn new(name: &str, jobs: usize) -> Self {
            let name = format!("amd-pictures-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            let mut config = CoreConfig::new(&folder);
            config.database = Some(folder.join("amd.sqlite3"));
            config.net.retry.max_attempts = 1;
            let net = Net::new(&config.net).unwrap();
            Self {
                pictures: Pictures::open(&config, &net),
                jobs: (0..jobs).map(|_| JobId::new()).collect(),
                now: Instant::now(),
                folder,
            }
        }

        /// Whose picture is tried from now until nothing more happens, in
        /// this order.
        async fn tried(&mut self) -> Vec<JobId> {
            // Port 9 of this machine: nothing listens there.
            let page = Url::parse("http://127.0.0.1:9/watch/1").unwrap();
            let mut tried = Vec::new();
            loop {
                let come = self.pictures.step(self.now, true, |id| {
                    let link = page.join(&format!("/{id}.png")).unwrap();
                    Some(picture_request(link, &page, &[]))
                });
                for fetched in come {
                    let failure = fetched.picture.unwrap_err();
                    assert_eq!(failure.kind, FailureKind::Network);
                    tried.push(fetched.id);
                }
                if self.pictures.tasks.is_empty() {
                    return tried;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    }

    impl Drop for Offline {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[tokio::test]
    async fn a_server_that_is_not_reached_is_tried_again_with_growing_pauses() {
        let mut offline = Offline::new("later", 1);
        let id = offline.jobs[0];
        offline.pictures.want(id, false);
        assert_eq!(offline.tried().await, [id]);
        for minutes in [1, 2, 4, 8] {
            let pause = Duration::from_secs(60 * minutes);
            offline.now += pause - Duration::from_secs(1);
            assert_eq!(offline.tried().await, [], "{minutes}");
            offline.now += Duration::from_secs(1);
            assert_eq!(offline.tried().await, [id], "{minutes}");
        }
        assert!(offline.pictures.is_idle(), "five times are enough");

        // Not before the pause is over, unless the network is back.
        offline.pictures.want(id, false);
        assert_eq!(offline.tried().await, [id]);
        assert_eq!(offline.tried().await, []);
        offline.pictures.try_again();
        assert_eq!(offline.tried().await, [id]);
        offline.pictures.forget(id);
        assert!(offline.pictures.is_idle());
    }

    #[tokio::test]
    async fn a_picture_that_is_looked_at_comes_before_all_that_wait() {
        let mut offline = Offline::new("order", MOST_WAITING + 10);
        for id in offline.jobs.clone() {
            offline.pictures.want(id, false);
        }
        assert_eq!(offline.pictures.waiting.len(), MOST_WAITING);
        let last = *offline.jobs.last().unwrap();
        offline.pictures.want(last, true);
        assert_eq!(offline.pictures.waiting.len(), MOST_WAITING);
        assert_eq!(offline.pictures.waiting[0].id, last);
        // It waits once, however often it is asked for.
        offline.pictures.want(last, true);
        let waits = offline.pictures.waiting.iter().filter(|w| w.id == last);
        assert_eq!(waits.count(), 1);
        // No more than a few at a time.
        let page = Url::parse("http://127.0.0.1:9/").unwrap();
        let request = |_| Some(picture_request(page.clone(), &page, &[]));
        offline.pictures.step(offline.now, false, request);
        assert_eq!(offline.pictures.tasks.len(), 0, "it must not ask now");
        offline.pictures.step(offline.now, true, request);
        assert_eq!(offline.pictures.tasks.len(), AT_ONCE);
    }

    #[tokio::test]
    async fn a_list_with_one_picture_asks_for_it_once_and_knows_when_nobody_was_asked() {
        let png = include_bytes!("../../../allmedia-thumbs/tests/pictures/plain.png");
        let server = allmedia_testkit::serve(allmedia_testkit::ServerConfig::new(1)).await;
        server.add_body("/t.png", png.to_vec(), "\"t\"");
        let page = Url::parse(&server.base).unwrap();
        let link = page.join("/t.png").unwrap();
        let mut offline = Offline::new("same", 2 * MOST_AT_ONCE);
        let request = |_| Some(picture_request(link.clone(), &page, &[]));
        let pictures = &mut offline.pictures;
        pictures.want(offline.jobs[0], false);
        let first = loop {
            if let Some(first) = pictures.step(offline.now, true, request).pop() {
                break first;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        assert!(first.picture.unwrap().is_some() && !first.was_here);

        for id in &offline.jobs[1..] {
            pictures.want(*id, false);
        }
        for many in [MOST_AT_ONCE, MOST_AT_ONCE - 1, 0] {
            let come = pictures.step(offline.now, true, request);
            assert_eq!(come.len(), many);
            let is_from_here = |f: &Fetched| f.was_here && matches!(f.picture, Ok(Some(_)));
            assert!(come.iter().all(is_from_here));
        }
        assert!(pictures.is_idle());
        assert_eq!(server.state.requests_to("/t.png").len(), 1);
    }
}
