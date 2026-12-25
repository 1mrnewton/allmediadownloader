//! Jobs that are read first and downloaded once the user has picked a
//! quality.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, atomic::Ordering};

use allmedia_core::{
    AddRequest, Choice, Core, CoreConfig, CoreError, CoreEvent, CoreHandle, FailureKind,
    Inspection, JobId, JobState, JobView,
};
use allmedia_extract::{
    ExtractError, Extraction,
    types::{FileInfo, Protocol},
};
use allmedia_store::Store;
use allmedia_testkit::{Server, ServerConfig, serve};
use support::*;

struct Setup {
    cfg: CoreConfig,
    server: Server,
    /// The content of the 360p format; the 720p one is the server's body.
    small: Arc<Vec<u8>>,
    site: Site,
    core: CoreHandle,
    _dir: TestDir,
}

/// A core with a database and one site, whose page offers two sizes. One
/// download runs at a time.
async fn setup(name: &str) -> Setup {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let small = server.add_file("/360.mp4", 100 * KIB, "\"small\"");
    let (low, high) = (server.url_for("/360.mp4"), server.url());
    let site = Site::new(move |url| {
        let mut stream = mp4("dash", 1080, url.join("/manifest.mpd").unwrap());
        stream.protocol = Protocol::Dash;
        page(
            url,
            "Two sizes",
            vec![
                mp4("360", 360, low.clone()),
                mp4("720", 720, high.clone()),
                stream,
            ],
        )
    });
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.max_active = 1;
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    Setup {
        cfg,
        server,
        small,
        site,
        core,
        _dir: dir,
    }
}

impl Setup {
    fn page(&self) -> String {
        format!("{}/watch/1", self.server.base)
    }

    async fn add(&self) -> JobId {
        self.core.add(ask(self.page())).await.unwrap()
    }

    /// A job that has been read and waits.
    async fn waiting(&self) -> JobId {
        let id = self.add().await;
        wait_for(&self.core, id, "the question", waits).await;
        id
    }
}

fn ask(url: impl Into<String>) -> AddRequest {
    AddRequest {
        ask: true,
        ..AddRequest::new(url)
    }
}

fn waits(j: &JobView) -> bool {
    j.state == JobState::Paused && j.details.awaiting_choice
}

fn formats(ids: &[&str]) -> Choice {
    Choice::Formats(ids.iter().map(|id| id.to_string()).collect())
}

fn selector(text: &str) -> Choice {
    Choice::Selector(text.to_owned())
}

async fn completes(core: &CoreHandle, id: JobId, body: &[u8]) -> JobView {
    let done = wait_for(core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.as_ref().unwrap()).unwrap(), body);
    assert!(!done.details.awaiting_choice);
    done
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_job_tells_what_it_offers_and_holds_no_slot() {
    let s = setup("choice-waits").await;
    let mut events = s.core.subscribe();
    let id = s.waiting().await;

    let j = job(&s.core, id).await;
    assert_eq!(j.details.title.as_deref(), Some("Two sizes"));
    assert_eq!(j.details.site.as_deref(), Some(Site::ID));
    assert_eq!(j.details.format, None, "nobody has chosen one");
    assert_eq!(j.details.queue_position, None);
    assert_eq!(j.dest, None);
    assert_eq!(s.server.state.requests.load(Ordering::SeqCst), 0);
    // The UIs were told in one event: paused, and why.
    let mut last = None;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Changed(j) = event {
            assert_eq!(j.details.awaiting_choice, j.state == JobState::Paused);
            last = Some(j);
        }
    }
    assert!(waits(&last.unwrap()));

    // The only slot is free for another download.
    let other = s.core.add(AddRequest::new(s.server.url())).await.unwrap();
    completes(&s.core, other, &s.server.body).await;
    assert!(waits(&job(&s.core, id).await));

    // What it offers comes from memory.
    let Inspection::Media { info, pick, .. } = s.core.choices(id).await.unwrap() else {
        panic!("not media");
    };
    let ids: Vec<_> = info.formats.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["360", "720", "dash"]);
    assert_eq!(pick.unwrap().ids, ["720"], "what nobody's choice would be");
    assert_eq!(s.site.extractions(), 1);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_chosen_format_is_downloaded_by_id_and_by_selector() {
    let s = setup("choice-made").await;
    for (choice, body, label) in [
        (formats(&["360"]), &s.small, "360p mp4"),
        (formats(&["720"]), &s.server.body, "720p mp4"),
        (selector("b[height<=360]"), &s.small, "360p mp4"),
        (selector(" b "), &s.server.body, "720p mp4"),
    ] {
        let id = s.waiting().await;
        s.core.choose(id, choice.clone()).await.unwrap();
        let done = completes(&s.core, id, body).await;
        assert_eq!(done.details.format.as_deref(), Some(label), "{choice:?}");
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_keeps_a_job_waiting() {
    for resume_on_start in [true, false] {
        let mut s = setup(&format!("choice-restart-{resume_on_start}")).await;
        s.cfg.resume_on_start = resume_on_start;
        let by_id = s.waiting().await;
        let by_selector = s.waiting().await;
        s.core.shutdown().await.unwrap();
        drop(s.core);

        // As if the app had been killed between saving the mark and the
        // state.
        let store = Store::open(s.cfg.database.as_ref().unwrap()).unwrap();
        store
            .set_state(by_selector, JobState::Probing)
            .await
            .unwrap();
        drop(store);

        let core = Core::spawn(s.cfg.clone()).await.unwrap();
        assert!(waits(&job(&core, by_id).await));
        assert!(waits(&job(&core, by_selector).await));
        assert_eq!(s.site.extractions(), 2, "a start asks no site anything");

        // Nothing is in memory any more: the page is read once again, and
        // then remembered.
        for _ in 0..2 {
            let offered = core.choices(by_id).await.unwrap();
            assert!(matches!(offered, Inspection::Media { .. }), "{offered:?}");
        }
        assert_eq!(s.site.extractions(), 3);
        core.choose(by_id, formats(&["360"])).await.unwrap();
        completes(&core, by_id, &s.small).await;

        // A choice can be made without asking what there is.
        core.choose(by_selector, formats(&["360"])).await.unwrap();
        let done = completes(&core, by_selector, &s.small).await;
        assert_eq!(done.details.format.as_deref(), Some("360p mp4"));
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_choice_starts_a_waiting_job() {
    let s = setup("choice-resume").await;
    let id = s.waiting().await;

    let Err(CoreError::NotAllowed(why)) = s.core.resume(id).await else {
        panic!("resumed without a choice");
    };
    assert_eq!(why, "choose a quality for this download first");

    // An ordinary paused job beside it is resumed; the waiting one is no
    // refusal.
    let paused = s
        .core
        .add(AddRequest {
            paused: true,
            ..AddRequest::new(s.server.url())
        })
        .await
        .unwrap();
    s.core.resume_all().await.unwrap();
    completes(&s.core, paused, &s.server.body).await;
    s.core.pause_all().await.unwrap();
    assert!(waits(&job(&s.core, id).await));
    // As for any job that is paused already.
    assert!(matches!(
        s.core.pause(id).await,
        Err(CoreError::NotAllowed(_))
    ));
    assert!(waits(&job(&s.core, id).await));
    assert_eq!(s.site.extractions(), 1);

    s.core.remove(id, true).await.unwrap();
    assert!(matches!(
        s.core.choices(id).await,
        Err(CoreError::NoSuchJob(_))
    ));
    assert!(matches!(
        s.core.choose(id, selector("b")).await,
        Err(CoreError::NoSuchJob(_))
    ));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_that_cannot_be_had_leaves_the_job_waiting() {
    let s = setup("choice-bad").await;
    let id = s.waiting().await;
    for bad in [
        selector("b[height<="),
        selector(""),
        formats(&[]),
        formats(&["1080"]),
        // Each has its own sound.
        formats(&["360", "720"]),
        formats(&["360", "720", "dash"]),
    ] {
        let refused = s.core.choose(id, bad.clone()).await;
        assert!(
            matches!(refused, Err(CoreError::InvalidFormat(_))),
            "{bad:?}: {refused:?}"
        );
        assert!(waits(&job(&s.core, id).await), "{bad:?}");
    }
    for (bad, kind, word) in [
        (formats(&["dash"]), FailureKind::NeedsStreams, "stream"),
        (selector("b[height<=100]"), FailureKind::Other, "quality"),
    ] {
        match s.core.choose(id, bad.clone()).await {
            Err(CoreError::Failed(why)) => {
                assert_eq!(why.kind, kind, "{bad:?}");
                assert!(why.message.contains(word), "{bad:?}: {why}");
            }
            other => panic!("{bad:?}: {other:?}"),
        }
        assert!(waits(&job(&s.core, id).await), "{bad:?}");
    }
    s.core.choose(id, formats(&["720"])).await.unwrap();
    completes(&s.core, id, &s.server.body).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_waiting_job_takes_a_choice() {
    let s = setup("choice-not-waiting").await;
    let done = s.core.add(AddRequest::new(s.page())).await.unwrap();
    completes(&s.core, done, &s.server.body).await;
    let paused = s
        .core
        .add(AddRequest {
            paused: true,
            ..ask(s.page())
        })
        .await
        .unwrap();
    for id in [done, paused] {
        assert!(!job(&s.core, id).await.details.awaiting_choice);
        assert!(matches!(
            s.core.choose(id, formats(&["360"])).await,
            Err(CoreError::NotAllowed(_))
        ));
        assert!(matches!(
            s.core.choices(id).await,
            Err(CoreError::NotAllowed(_))
        ));
    }
    // Added paused, it has not been read yet. Resumed, it is, and asks.
    s.core.resume(paused).await.unwrap();
    wait_for(&s.core, paused, "the question", waits).await;
    // The choice is made once.
    s.core.choose(paused, formats(&["360"])).await.unwrap();
    assert!(matches!(
        s.core.choose(paused, formats(&["720"])).await,
        Err(CoreError::NotAllowed(_))
    ));
    completes(&s.core, paused, &s.small).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_has_nothing_to_choose() {
    let s = setup("choice-file").await;
    let plain = s.core.add(ask(s.server.url())).await.unwrap();
    completes(&s.core, plain, &s.server.body).await;

    // A video opened by its own address is a file as well.
    let body = s.server.add_file("/clip.mp4", 40 * KIB, "\"v1\"");
    let clip = s
        .core
        .add(ask(s.server.url_for("/clip.mp4")))
        .await
        .unwrap();
    completes(&s.core, clip, &body).await;

    let file = s.server.url();
    s.site.set(move |url| {
        let shared = FileInfo::new(Site::ID, "notes.pdf", file.clone(), url.clone());
        Ok(Extraction::File(Box::new(shared)))
    });
    let shared = s.add().await;
    let done = completes(&s.core, shared, &s.server.body).await;
    assert_eq!(done.name, "notes.pdf");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_media_without_any_file_fails_instead_of_asking() {
    let s = setup("choice-none").await;
    s.site.set(|url| {
        let mut dash = mp4("dash", 720, url.join("/manifest.mpd").unwrap());
        dash.protocol = Protocol::Dash;
        page(url, "Live show", vec![dash])
    });
    let id = s.add().await;
    expect_failure(&s.core, id, FailureKind::NeedsStreams).await;

    // It still asks once the site offers a file.
    let file = s.server.url();
    s.site
        .set(move |url| page(url, "Live show", vec![mp4("720", 720, file.clone())]));
    s.core.resume(id).await.unwrap();
    wait_for(&s.core, id, "the question", waits).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_selector_given_with_the_question_is_a_suggestion() {
    let s = setup("choice-suggestion").await;
    let id = s
        .core
        .add(AddRequest {
            format: Some("b[height<=360]".into()),
            ..ask(s.page())
        })
        .await
        .unwrap();
    wait_for(&s.core, id, "the question", waits).await;
    let Inspection::Media { pick, .. } = s.core.choices(id).await.unwrap() else {
        panic!("not media");
    };
    assert_eq!(pick.unwrap().ids, ["360"]);
    s.core.choose(id, formats(&["720"])).await.unwrap();
    completes(&s.core, id, &s.server.body).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_the_page_does_not_have_is_asked_for_again() {
    let s = setup("choice-unknown").await;
    let bad = [
        (formats(&["9999"]), FailureKind::FormatGone, "you chose"),
        (formats(&["dash"]), FailureKind::NeedsStreams, "stream"),
        (selector("b[height<=10]"), FailureKind::Other, "quality"),
    ];
    let mut ids = Vec::new();
    for _ in &bad {
        ids.push(s.waiting().await);
    }
    s.core.shutdown().await.unwrap();
    drop(s.core);

    // After a restart nobody knows yet what the pages offer.
    let core = Core::spawn(s.cfg.clone()).await.unwrap();
    for (id, (choice, kind, word)) in ids.into_iter().zip(bad) {
        core.choose(id, choice.clone()).await.unwrap();
        let reason = expect_failure(&core, id, kind).await;
        assert!(reason.contains(word), "{choice:?}: {reason}");
        assert!(reason.contains("choose another"), "{choice:?}: {reason}");

        core.resume(id).await.unwrap();
        let j = wait_for(&core, id, "the question", waits).await;
        assert_eq!(j.details.failure, None);
        let Inspection::Media { pick, .. } = core.choices(id).await.unwrap() else {
            panic!("not media");
        };
        assert_eq!(pick.unwrap().ids, ["720"], "the bad choice is forgotten");
        core.choose(id, formats(&["360"])).await.unwrap();
        completes(&core, id, &s.small).await;
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_outlives_a_page_that_cannot_be_read() {
    let s = setup("choice-kept").await;
    let id = s.waiting().await;
    s.site.set(|_| Err(ExtractError::RateLimited));
    s.core.choose(id, formats(&["360"])).await.unwrap();
    expect_failure(&s.core, id, FailureKind::RateLimited).await;

    let (low, high) = (s.server.url_for("/360.mp4"), s.server.url());
    s.site.set(move |url| {
        let both = vec![mp4("360", 360, low.clone()), mp4("720", 720, high.clone())];
        page(url, "Two sizes", both)
    });
    s.core.resume(id).await.unwrap();
    completes(&s.core, id, &s.small).await;
    s.core.shutdown().await.unwrap();
}
