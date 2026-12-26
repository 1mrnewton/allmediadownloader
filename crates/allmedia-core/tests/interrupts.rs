//! A pause, a removal or a shutdown that arrives while a page is being
//! looked at: at the start of a job, in the middle of a download whose link
//! has expired, and for a look without a job. The site never answers in
//! these tests, so whatever waits for it waits for ever.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_core::{AddRequest, Core, CoreConfig, CoreError, CoreHandle, JobId, JobState, Url};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::*;

const SIZE: usize = 2048 * KIB;

/// Shorter than the time a shutdown gives downloads to stop (5 s), so what
/// ends within it did not just run out of time.
const PROMPT: Duration = Duration::from_secs(3);

struct Setup {
    dir: TestDir,
    cfg: CoreConfig,
    server: Server,
    site: Site,
    core: CoreHandle,
    /// Where the page says its file is.
    link: Arc<Mutex<Url>>,
}

/// A core with a database and one site, whose page offers one format.
async fn setup(name: &str) -> Setup {
    let server = serve(ServerConfig::new(SIZE)).await;
    let link = Arc::new(Mutex::new(server.url()));
    let site = Site::new({
        let link = link.clone();
        move |url| {
            let file = link.lock().unwrap().clone();
            page(url, "Clip", vec![mp4("720", 720, file)])
        }
    });
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.connections = Some(1);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    Setup {
        dir,
        cfg,
        server,
        site,
        core,
        link,
    }
}

impl Setup {
    async fn add(&self) -> JobId {
        let page = format!("{}/watch/1", self.server.base);
        self.core.add(AddRequest::new(page)).await.unwrap()
    }

    /// A job whose page is being looked at for the first time.
    async fn extracting(&self) -> JobId {
        self.site.go_silent(true);
        let id = self.add().await;
        wait_until("the look at the page", || self.site.extractions() == 1).await;
        id
    }

    /// A job part-way through its file whose link has expired, and which
    /// waits for the page to tell the new one.
    async fn refreshing(&self) -> JobId {
        hold_back(&self.server);
        let id = self.add().await;
        wait_for(&self.core, id, "saved progress", |j| j.downloaded > 0).await;
        self.site.go_silent(true);
        *self.link.lock().unwrap() = self.server.url_for("/signed-again.bin");
        *self.server.state.valid_path.lock().unwrap() = "/signed-again.bin".into();
        let_through(&self.server);
        wait_until("the second look at the page", || {
            self.site.extractions() == 2
        })
        .await;
        id
    }

    async fn shut_down_promptly(&self) {
        tokio::time::timeout(PROMPT, self.core.shutdown())
            .await
            .expect("the shutdown waited for the site")
            .unwrap();
    }

    /// The job is finished by `core`, and the file is right.
    async fn completes(&self, core: &CoreHandle, id: JobId) {
        let done = wait_for(core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(
            std::fs::read(done.dest.unwrap()).unwrap(),
            *self.server.body
        );
    }

    fn files(&self) -> Vec<String> {
        std::fs::read_dir(self.dir.join("downloads"))
            .map(|dir| {
                dir.map(|f| f.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_during_the_first_look() {
    let s = setup("pause-extraction").await;
    let id = s.extracting().await;
    s.core.pause(id).await.unwrap();
    assert_eq!(job(&s.core, id).await.state, JobState::Paused);

    s.site.go_silent(false);
    s.core.resume(id).await.unwrap();
    s.completes(&s.core, id).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_during_the_first_look() {
    let s = setup("remove-extraction").await;
    let id = s.extracting().await;
    s.core.remove(id, true).await.unwrap();
    assert!(s.core.list().await.unwrap().is_empty());
    s.shut_down_promptly().await;
    assert!(s.files().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_during_the_first_look() {
    let s = setup("shutdown-extraction").await;
    let id = s.extracting().await;
    s.shut_down_promptly().await;

    s.site.go_silent(false);
    let core = Core::spawn(s.cfg.clone()).await.unwrap();
    s.completes(&core, id).await;
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_while_a_fresh_link_is_looked_for() {
    let s = setup("pause-refresh").await;
    let id = s.refreshing().await;
    s.core.pause(id).await.unwrap();
    let paused = tokio::time::timeout(PROMPT, wait_for(&s.core, id, "pause", is(JobState::Paused)))
        .await
        .expect("the pause waited for the site");
    assert!(paused.downloaded > 0, "what was downloaded is kept");
    assert_eq!(paused.details.failure, None);

    let before = s.server.state.range_log.lock().unwrap().len();
    s.site.go_silent(false);
    s.core.resume(id).await.unwrap();
    s.completes(&s.core, id).await;
    assert_eq!(
        ranges_since(&s.server, before),
        [format!("bytes={}-{}", paused.downloaded, SIZE - 1)],
        "only the rest was asked for"
    );
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_that_is_taken_back_at_once() {
    let s = setup("pause-resume").await;
    hold_back(&s.server);
    let id = s.add().await;
    wait_for(&s.core, id, "saved progress", |j| j.downloaded > 0).await;

    // Nothing in between: the download has had no time to stop.
    s.core.pause(id).await.unwrap();
    s.core.resume(id).await.unwrap();
    s.core.pause_all().await.unwrap();
    s.core.resume_all().await.unwrap();
    let_through(&s.server);
    s.completes(&s.core, id).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_while_a_fresh_link_is_looked_for() {
    let s = setup("remove-refresh").await;
    let id = s.refreshing().await;
    s.core.remove(id, true).await.unwrap();
    assert!(s.core.list().await.unwrap().is_empty());
    s.shut_down_promptly().await;
    assert!(s.files().is_empty(), "{:?}", s.files());

    let core = Core::spawn(s.cfg.clone()).await.unwrap();
    assert!(core.list().await.unwrap().is_empty(), "it stays removed");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_while_a_fresh_link_is_looked_for() {
    let s = setup("shutdown-refresh").await;
    let id = s.refreshing().await;
    s.shut_down_promptly().await;

    let before = s.server.state.range_log.lock().unwrap().len();
    s.site.go_silent(false);
    let core = Core::spawn(s.cfg.clone()).await.unwrap();
    s.completes(&core, id).await;
    let asked = ranges_since(&s.server, before);
    assert!(
        asked.iter().all(|r| range_start(r) > 0),
        "it carried on where it was ({asked:?})"
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_while_a_link_is_inspected() {
    let s = setup("shutdown-inspect").await;
    s.site.go_silent(true);
    let page = format!("{}/watch/1", s.server.base);
    let look = tokio::spawn({
        let core = s.core.clone();
        async move { core.inspect(&page).await }
    });
    wait_until("the look at the page", || s.site.extractions() == 1).await;

    // The core has other things to do meanwhile.
    assert!(s.core.list().await.unwrap().is_empty());
    s.shut_down_promptly().await;
    let answer = tokio::time::timeout(PROMPT, look)
        .await
        .expect("the caller is still waiting for the site")
        .unwrap();
    assert!(matches!(answer, Err(CoreError::Shutdown)), "{answer:?}");
}
