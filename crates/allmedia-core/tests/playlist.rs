//! Links that lead to several items: one job for each, in the place of the
//! job that found them.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::HashSet,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Ask, Choice, Core, CoreConfig, CoreEvent, CoreHandle, FailureKind, JobId, JobState,
    JobView,
};
use allmedia_extract::{
    ExtractError, Extraction, Url,
    types::{LeftOut, LeftOutReason, PlaylistEntry},
};
use allmedia_store::{JobRecord, Store};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::*;

const BIG: usize = 2048 * KIB;

/// A core with a database and `site`.
async fn start(name: &str, site: &Site) -> (TestDir, CoreConfig, CoreHandle) {
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    (dir, cfg, core)
}

/// Three small files on a server.
async fn three_files() -> (Server, Vec<(Url, Arc<Vec<u8>>)>) {
    let server = serve(ServerConfig::new(10)).await;
    let files = (1..=3)
        .map(|n| {
            let path = format!("/file-{n}.bin");
            let body = server.add_file(&path, n * 50 * KIB, &format!("\"{n}\""));
            (server.url_for(&path), body)
        })
        .collect();
    (server, files)
}

fn links(files: &[(Url, Arc<Vec<u8>>)]) -> Vec<Url> {
    files.iter().map(|(url, _)| url.clone()).collect()
}

/// A site whose every page is one list of these links.
fn site_of(title: &str, links: Vec<Url>) -> Site {
    let title = title.to_owned();
    Site::new(move |url| list(url, Some(&title), links.iter().map(link).collect()))
}

/// Waits until there are `n` jobs and all have come to an end.
async fn all_end(core: &CoreHandle, n: usize) -> Vec<JobView> {
    wait_for_list(core, "the end of all", |jobs| {
        jobs.len() == n && jobs.iter().all(|j| j.state.is_terminal())
    })
    .await
}

fn urls(jobs: &[JobView]) -> Vec<&str> {
    jobs.iter().map(|j| j.url.as_str()).collect()
}

fn reason(job: &JobView) -> &str {
    match &job.state {
        JobState::Failed { reason } => reason,
        other => panic!("{other:?}: {job:?}"),
    }
}

fn body_of(job: &JobView) -> Vec<u8> {
    assert_eq!(job.state, JobState::Completed, "{job:?}");
    std::fs::read(job.dest.as_ref().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_links_becomes_its_files_in_order() {
    let (server, files) = three_files().await;
    let site = site_of(" Holiday ", links(&files));
    let (dir, cfg, core) = start("list-links", &site).await;
    let mut events = core.subscribe();
    let paused = |n: usize| AddRequest {
        paused: true,
        ..AddRequest::new(server.url_for(&format!("/other-{n}.bin")))
    };
    let before = core.add(paused(1)).await.unwrap();
    // It gets its place while another job stands behind it.
    let id = core
        .add(AddRequest {
            paused: true,
            dir: Some(dir.join("elsewhere")),
            filename: Some("one name.bin".into()),
            ..AddRequest::new(format!("{}/watch/list", server.base))
        })
        .await
        .unwrap();
    let after = core.add(paused(2)).await.unwrap();
    core.resume(id).await.unwrap();

    let jobs = wait_for_list(&core, "three files", |jobs| {
        jobs.iter().filter(|j| is(JobState::Completed)(j)).count() == 3
    })
    .await;
    assert_eq!(jobs.len(), 5);
    assert_eq!((jobs[0].id, jobs[4].id), (before, after));
    for (index, (job, (url, body))) in jobs[1..4].iter().zip(&files).enumerate() {
        assert_eq!(job.url, url.as_str());
        assert_eq!(&body_of(job), &**body);
        assert_eq!(
            job.dest.as_ref().unwrap(),
            &dir.join("elsewhere")
                .join(format!("file-{}.bin", index + 1))
        );
        let place = job.details.playlist.as_ref().unwrap();
        assert_eq!(place.title.as_deref(), Some("Holiday"));
        assert_eq!((place.index, place.count), (index, 3));
    }
    assert_eq!(jobs[0].details.playlist, None);

    // The UIs hear of the new ones first and then that the old one is gone.
    let mut told = Vec::new();
    let mut known = HashSet::new();
    while told.iter().filter(|j| **j == id).count() < 2 {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv());
        match event.await.expect("nobody said the list is gone").unwrap() {
            CoreEvent::Added(j) => {
                assert!(known.insert(j.id), "told twice: {j:?}");
                told.push(j.id);
            }
            CoreEvent::Changed(j) => assert!(known.contains(&j.id), "{j:?}"),
            CoreEvent::Progress(batch) => {
                assert!(batch.iter().all(|p| known.contains(&p.id)));
            }
            CoreEvent::Removed(gone) => told.push(gone),
            _ => {}
        }
    }
    let (a, b, c) = (jobs[1].id, jobs[2].id, jobs[3].id);
    assert_eq!(told, [before, id, after, a, b, c, id]);

    // A restart keeps them where they are.
    core.shutdown().await.unwrap();
    drop(core);
    let core = Core::spawn(cfg).await.unwrap();
    let again = core.list().await.unwrap();
    assert_eq!(again, jobs);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn items_are_called_what_the_list_calls_them_before_anybody_asks_for_them() {
    const ITEMS: usize = 20;
    let server = serve(ServerConfig::new(10)).await;
    let paths: Vec<String> = (0..ITEMS).map(|n| format!("/get/{n}")).collect();
    for path in &paths {
        server.add_file(path, KIB, "\"item\"");
    }
    let links: Vec<Url> = paths.iter().map(|path| server.url_for(path)).collect();
    let titled = move |url: &Url| {
        let entry = |(n, link): (usize, &Url)| {
            // As a stranger has written it.
            PlaylistEntry::titled(link.clone(), Some(format!("Lesson {n}/{ITEMS}")))
        };
        list(url, None, links.iter().enumerate().map(entry).collect())
    };
    let site = Site::new(titled);
    let (_dir, mut cfg, core) = start("list-titles", &site).await;
    core.shutdown().await.unwrap();
    drop(core);
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let id = core
        .add(AddRequest {
            ask: Ask::Always,
            ..AddRequest::new(format!("{}/watch/list", server.base))
        })
        .await
        .unwrap();
    wait_for(&core, id, "a choice", |j| j.details.awaiting_choice).await;
    // Three pages that say nothing are being read, so that no item is.
    site.go_silent(true);
    let mut others = Vec::new();
    for n in 0..3 {
        let request = AddRequest::new(format!("{}/watch/{n}", server.base));
        others.push(core.add(request).await.unwrap());
    }
    let choice = Choice::Items {
        items: (0..ITEMS).collect(),
        selector: None,
    };
    core.choose(id, choice).await.unwrap();

    let titles: Vec<String> = (0..ITEMS).map(|n| format!("Lesson {n}_{ITEMS}")).collect();
    let names = |jobs: &[JobView]| -> Vec<String> {
        let items = jobs.iter().filter(|j| !others.contains(&j.id));
        items.map(|j| j.name.clone()).collect()
    };
    let asked = || -> usize {
        let asked = paths
            .iter()
            .map(|path| server.state.requests_to(path).len());
        asked.sum()
    };
    assert_eq!(names(&core.list().await.unwrap()), titles);
    core.pause_all().await.unwrap();
    core.shutdown().await.unwrap();
    drop(core);
    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(names(&core.list().await.unwrap()), titles);
    assert_eq!(asked(), 0);

    // A file has the name its server gives it.
    for id in &others {
        core.remove(*id, false).await.unwrap();
    }
    core.resume_all().await.unwrap();
    let done = all_end(&core, ITEMS).await;
    let files: Vec<String> = (0..ITEMS).map(|n| n.to_string()).collect();
    assert_eq!(names(&done), files);
    assert!(done.iter().all(is(JobState::Completed)));
    core.shutdown().await.unwrap();
}

/// A post with two videos that have no link but the post's. The first is the
/// server's file, the second is at `/second.mp4`.
fn post(url: &Url, first: &Url, second: &Url, turned: bool) -> Result<Extraction, ExtractError> {
    let item = |id: &str, file: &Url| {
        let mut info = media(url, "Clip", vec![mp4("720", 720, file.clone())]);
        info.id = id.into();
        whole(info)
    };
    let mut entries = vec![item("x-1", first), item("x-2", second)];
    if turned {
        entries.reverse();
    }
    list(url, None, entries)
}

#[tokio::test(flavor = "multi_thread")]
async fn items_without_links_go_on_as_themselves_after_a_restart() {
    let server = serve(ServerConfig::new(BIG)).await;
    let second = server.add_file("/second.mp4", BIG, "\"second\"");
    let (a, b) = (server.url(), server.url_for("/second.mp4"));
    let (one, two) = (a.clone(), b.clone());
    let site = Site::new(move |url| post(url, &one, &two, false));
    let (_dir, mut cfg, core) = start("list-carousel", &site).await;
    cfg.connections = Some(1);
    core.shutdown().await.unwrap();
    drop(core);
    hold_back(&server);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let page = format!("{}/watch/post", server.base);
    core.add(AddRequest::new(&page)).await.unwrap();

    let jobs = wait_for_list(&core, "saved progress of both", |jobs| {
        jobs.len() == 2 && jobs.iter().all(|j| j.downloaded > 0)
    })
    .await;
    assert_eq!(urls(&jobs), [&page, &page]);
    // They were called by their titles from the start, and have a file each.
    let names: HashSet<&str> = jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, HashSet::from(["Clip.mp4", "Clip (1).mp4"]));
    core.shutdown().await.unwrap();
    drop(core);

    // The post shows them the other way round by now.
    site.set(move |url| post(url, &a, &b, true));
    let_through(&server);
    let asked = server.state.range_log.lock().unwrap().len();
    let core = Core::spawn(cfg).await.unwrap();
    let done = all_end(&core, 2).await;
    assert_eq!(body_of(&done[0]), *server.body);
    assert_eq!(body_of(&done[1]), *second);
    for (index, (job, was)) in done.iter().zip(&jobs).enumerate() {
        assert_eq!((job.id, &job.dest), (was.id, &was.dest));
        assert_eq!(job.details.playlist.as_ref().unwrap().index, index);
    }
    let asked = ranges_since(&server, asked);
    assert!(asked.iter().all(|r| range_start(r) > 0), "{asked:?}");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_expires_is_found_again_for_the_same_item() {
    let server = serve(ServerConfig::new(BIG)).await;
    let small = server.add_file("/second.mp4", 100 * KIB, "\"second\"");
    let (a, b) = (server.url(), server.url_for("/second.mp4"));
    let again = server.url_for("/signed-again.bin");
    let second = b.clone();
    let site = Site::new(move |url| post(url, &a, &second, false));
    let (_dir, mut cfg, core) = start("list-refresh", &site).await;
    core.shutdown().await.unwrap();
    drop(core);
    cfg.connections = Some(1);
    hold_back(&server);
    let core = Core::spawn(cfg).await.unwrap();
    let page = format!("{}/watch/post", server.base);
    core.add(AddRequest::new(page)).await.unwrap();
    wait_for_list(&core, "one done, one part-way", |jobs| {
        jobs.len() == 2 && jobs[0].downloaded > 0 && jobs[1].state == JobState::Completed
    })
    .await;

    site.set(move |url| post(url, &again, &b, true));
    *server.state.valid_path.lock().unwrap() = "/signed-again.bin".into();
    let_through(&server);
    let done = all_end(&core, 2).await;
    assert_eq!(body_of(&done[0]), *server.body);
    assert_eq!(body_of(&done[1]), *small);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_is_gone_is_not_replaced_by_another() {
    let server = serve(ServerConfig::new(10)).await;
    let file = server.url();
    let clip = move |url: &Url, id: &str| {
        let mut info = media(url, id, vec![mp4("720", 720, file.clone())]);
        info.id = id.into();
        info
    };
    let entries = clip.clone();
    let site = Site::new(move |url| {
        let items = ["x-1", "x-2"].map(|id| whole(entries(url, id)));
        list(url, None, items.into())
    });
    let (_dir, mut cfg, core) = start("list-gone", &site).await;
    core.shutdown().await.unwrap();
    drop(core);
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    // The post is read as a list once and then never answers.
    let (silent, entries) = (site.clone(), clip.clone());
    site.set(move |url| {
        silent.go_silent(true);
        let items = ["x-1", "x-2"].map(|id| whole(entries(url, id)));
        list(url, None, items.into())
    });
    let page = format!("{}/watch/post", server.base);
    core.add(AddRequest::new(page)).await.unwrap();
    let jobs = wait_for_list(&core, "the items", |jobs| jobs.len() == 2).await;
    core.pause_all().await.unwrap();

    // One video is left in the post.
    site.go_silent(false);
    site.set(move |url| Ok(Extraction::Media(Box::new(clip(url, "x-2")))));
    core.resume_all().await.unwrap();
    let ended = all_end(&core, 2).await;
    assert_eq!(ended[0].id, jobs[0].id);
    assert_eq!(ended[0].details.failure, Some(FailureKind::NotFound));
    assert_eq!(
        reason(&ended[0]),
        "this item is no longer in the post or list it came from"
    );
    assert_eq!(ended[1].name, "x-2.mp4");
    assert_eq!(body_of(&ended[1]), *server.body);
    core.shutdown().await.unwrap();
}

/// A video of a post whose server doesn't answer for a while.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_was_left_out_says_why_and_can_be_had_later() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let file = server.url();
    let post = move |url: &Url, ids: &[&str], left_out: Vec<LeftOut>| {
        let clip = |id: &&str| {
            let mut info = media(url, id, vec![mp4("720", 720, file.clone())]);
            info.id = (*id).into();
            whole(info)
        };
        let mut found = list(url, None, ids.iter().map(clip).collect())?;
        if let Extraction::Playlist(list) = &mut found {
            list.left_out = left_out;
        }
        Ok(found)
    };
    let all = ["x-1", "x-2", "x-3"];
    let site = Site::new(|_| Err(ExtractError::NotFound));
    let (silent, first) = (site.clone(), post.clone());
    // The post is read as a list once and then never answers.
    site.set(move |url| {
        silent.go_silent(true);
        first(url, &all, vec![])
    });
    let (_dir, _cfg, core) = start("list-left-out", &site).await;
    let page = format!("{}/watch/post", server.base);
    core.add(AddRequest::new(page)).await.unwrap();
    wait_for_list(&core, "the items", |jobs| jobs.len() == 3).await;
    core.pause_all().await.unwrap();

    let words = "the server of this video does not answer";
    let without = post.clone();
    site.set(move |url| {
        let out = LeftOut::new("x-2", 1, LeftOutReason::NoAnswer, words);
        without(url, &["x-1", "x-3"], vec![out])
    });
    site.go_silent(false);
    core.resume_all().await.unwrap();
    let ended = all_end(&core, 3).await;
    assert_eq!(ended[1].details.failure, Some(FailureKind::Network));
    assert_eq!(reason(&ended[1]), words);
    // It is called what it is called in the post.
    assert_eq!(ended[1].name, "x-2");
    for n in [0, 2] {
        assert_eq!(body_of(&ended[n]), *server.body);
    }

    site.set(move |url| post(url, &all, vec![]));
    core.resume(ended[1].id).await.unwrap();
    let ended = all_end(&core, 3).await;
    assert_eq!(ended[1].name, "x-2.mp4");
    assert_eq!(body_of(&ended[1]), *server.body);
    core.shutdown().await.unwrap();
}

/// Three videos with one id between them. One does not answer when the post
/// is read first, and another one the next time: there are two both times.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_shares_its_id_is_not_replaced_when_another_is_left_out() {
    let server = serve(ServerConfig::new(10)).await;
    let all = ["one", "two", "three"];
    let bodies = all.map(|name| {
        let body = format!("this is {name}").into_bytes();
        server.add_body(&format!("/{name}.mp4"), body, "\"v\"")
    });
    let files = all.map(|name| server.url_for(&format!("/{name}.mp4")));
    let post = move |url: &Url, without: usize| {
        let clips = (0..3).filter(|n| *n != without).map(|n| {
            let mut info = media(url, all[n], vec![mp4("720", 720, files[n].clone())]);
            info.id = "p".into();
            whole(info)
        });
        let mut found = list(url, None, clips.collect())?;
        if let Extraction::Playlist(list) = &mut found {
            let out = LeftOut::new("p", without, LeftOutReason::NoAnswer, "it does not answer");
            list.left_out = vec![out];
        }
        Ok(found)
    };
    let site = Site::new(|_| Err(ExtractError::NotFound));
    let (silent, first) = (site.clone(), post.clone());
    // The post is read as a list once and then never answers.
    site.set(move |url| {
        silent.go_silent(true);
        first(url, 0)
    });
    let (_dir, _cfg, core) = start("list-left-out-shared", &site).await;
    let page = format!("{}/watch/post", server.base);
    core.add(AddRequest::new(page)).await.unwrap();
    wait_for_list(&core, "the items", |jobs| jobs.len() == 2).await;
    core.pause_all().await.unwrap();

    site.set(move |url| post(url, 2));
    site.go_silent(false);
    core.resume_all().await.unwrap();
    let ended = all_end(&core, 2).await;
    assert_eq!(body_of(&ended[0]), *bodies[1], "the second is the second");
    assert_eq!(ended[1].details.failure, Some(FailureKind::Network));
    assert_eq!(reason(&ended[1]), "it does not answer");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_shared_its_id_is_not_replaced_by_the_one_left() {
    let server = serve(ServerConfig::new(10)).await;
    // The two have one id between them, or none. The first is taken out of
    // the post, which is a list of one from then on, or that one by itself.
    for (id, is_list) in [("p", true), ("p", false), ("", true), ("", false)] {
        let file = server.url();
        let clip = move |url: &Url, title: &str| {
            let mut info = media(url, title, vec![mp4("720", 720, file.clone())]);
            info.id = id.into();
            info
        };
        let both = clip.clone();
        let site = Site::new(|_| Err(ExtractError::NotFound));
        let silent = site.clone();
        // The post is read as a list once and then never answers.
        site.set(move |url| {
            silent.go_silent(true);
            list(
                url,
                None,
                ["one", "two"].map(|t| whole(both(url, t))).into(),
            )
        });
        let (_dir, _cfg, core) = start("list-shared-id", &site).await;
        let page = format!("{}/watch/post", server.base);
        core.add(AddRequest::new(page)).await.unwrap();
        wait_for_list(&core, "the items", |jobs| jobs.len() == 2).await;
        core.pause_all().await.unwrap();

        let left = clip.clone();
        site.set(move |url| {
            let two = left(url, "two");
            if is_list {
                list(url, None, vec![whole(two)])
            } else {
                Ok(Extraction::Media(Box::new(two)))
            }
        });
        site.go_silent(false);
        core.resume_all().await.unwrap();
        for job in all_end(&core, 2).await {
            let gone = Some(FailureKind::NotFound);
            assert_eq!(job.details.failure, gone, "{id:?} {is_list} {job:?}");
            assert!(reason(&job).contains("no longer in the post"));
            assert_eq!(job.dest, None, "no file of another item");
        }
        core.shutdown().await.unwrap();
    }
}

/// The rows of a database, for a test that changes them.
async fn rows(cfg: &CoreConfig) -> (Store, Vec<JobRecord>) {
    let store = Store::open(cfg.database.as_ref().unwrap()).unwrap();
    let rows = store.list_jobs().await.unwrap();
    (store, rows)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expansion_that_was_cut_off_loses_and_doubles_nothing() {
    // How many of the three items had been written when the app was killed.
    for written in 0..=3 {
        let (server, files) = three_files().await;
        let site = site_of("List", links(&files));
        let (_dir, mut cfg, core) = start(&format!("list-cut-{written}"), &site).await;
        cfg.max_active = Some(1);
        // The job is caught while it looks at its link.
        site.go_silent(true);
        let page = format!("{}/watch/list", server.base);
        let id = core.add(AddRequest::new(&page)).await.unwrap();
        wait_for(&core, id, "a look", is(JobState::Probing)).await;
        core.shutdown().await.unwrap();
        drop(core);
        let (store, mut found) = rows(&cfg).await;
        let old = found.remove(0);
        assert!(found.is_empty());
        drop(store);

        // Then it is replaced, and none of the new jobs gets anywhere.
        site.go_silent(false);
        server
            .state
            .header_delay_ms
            .store(600_000, Ordering::SeqCst);
        let core = Core::spawn(cfg.clone()).await.unwrap();
        wait_for_list(&core, "the items", |jobs| jobs.len() == 3).await;
        core.shutdown().await.unwrap();
        drop(core);
        server.state.header_delay_ms.store(0, Ordering::SeqCst);

        // Back to the middle of it: the old row is there still, and some of
        // the new ones are.
        let (store, new) = rows(&cfg).await;
        assert_eq!(new.len(), 3);
        store.insert_job(old).await.unwrap();
        for row in &new[written..] {
            store.delete_job(row.id).await.unwrap();
        }
        drop(store);
        let looks = site.extractions();

        let core = Core::spawn(cfg.clone()).await.unwrap();
        let done = all_end(&core, 3).await;
        for (job, (url, body)) in done.iter().zip(&files) {
            assert_eq!(job.url, url.as_str(), "{written}");
            assert_eq!(&body_of(job), &**body, "{written}");
        }
        let ids: Vec<JobId> = done.iter().map(|j| j.id).collect();
        assert!(!ids.contains(&id));
        let all_there = written == 3;
        assert_eq!(
            ids == new.iter().map(|r| r.id).collect::<Vec<_>>(),
            all_there
        );
        assert_eq!(site.extractions() - looks, usize::from(!all_there));
        core.shutdown().await.unwrap();
        drop(core);
        assert_eq!(rows(&cfg).await.1.len(), 3);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_thousands_does_not_flood_the_events() {
    const ITEMS: usize = 5000;
    let site = Site::new(|_| Err(ExtractError::NotFound));
    let silent = site.clone();
    site.set(move |url| {
        // Its items are never answered, so nothing but the list goes on.
        silent.go_silent(true);
        let items = (0..ITEMS).map(|n| link(&url.join(&format!("/watch/{n}")).unwrap()));
        list(url, Some("Many"), items.collect())
    });
    let (_dir, cfg, core) = start("list-thousands", &site).await;
    let mut events = core.subscribe();
    // What a UI knows from events alone, once the list is gone from it.
    let reader = tokio::spawn(async move {
        let mut known: Vec<JobView> = Vec::new();
        loop {
            match events.recv().await.expect("the reader was overrun") {
                CoreEvent::Added(j) => known.push(j),
                CoreEvent::Removed(id) => {
                    known.retain(|j| j.id != id);
                    return known;
                }
                _ => {}
            }
        }
    });
    let id = core
        .add(AddRequest::new("http://127.0.0.1:9/watch/list"))
        .await
        .unwrap();
    let known = tokio::time::timeout(Duration::from_secs(60), reader);
    let known = known.await.expect("the list never went").unwrap();
    let jobs = core.list().await.unwrap();
    assert_eq!(jobs.len(), ITEMS);
    assert!(jobs.iter().all(|j| j.id != id));
    let ids = |jobs: &[JobView]| jobs.iter().map(|j| j.id).collect::<Vec<_>>();
    assert_eq!(ids(&known), ids(&jobs));
    for (n, job) in jobs.iter().enumerate() {
        assert_eq!(job.url, format!("http://127.0.0.1:9/watch/{n}"));
        assert_eq!(job.details.playlist.as_ref().unwrap().index, n);
    }
    core.shutdown().await.unwrap();
    drop(core);
    assert_eq!(rows(&cfg).await.1.len(), ITEMS);
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_inside_lists_are_followed_three_deep() {
    let (server, files) = three_files().await;
    let bottom = links(&files);
    // a holds b, b holds c, c holds d, and each has a file behind that.
    let site = Site::new(move |url| {
        let (next, file) = match url.path() {
            "/watch/a" => ("/watch/b", 0),
            "/watch/b" => ("/watch/c", 1),
            "/watch/c" => ("/watch/d", 2),
            _ => ("/watch/e", 0),
        };
        let next = url.join(next).unwrap();
        list(
            url,
            Some(url.path()),
            vec![link(&next), link(&bottom[file])],
        )
    });
    let (_dir, cfg, core) = start("list-nested", &site).await;
    let top = format!("{}/watch/a", server.base);
    core.add(AddRequest::new(top)).await.unwrap();
    let last = core.add(AddRequest::new(files[0].0.clone())).await.unwrap();
    let jobs = all_end(&core, 5).await;
    let deepest = format!("{}/watch/d", server.base);
    let (one, two, three) = (&files[0].0, &files[1].0, &files[2].0);
    assert_eq!(
        urls(&jobs),
        [
            &deepest,
            three.as_str(),
            two.as_str(),
            one.as_str(),
            one.as_str()
        ]
    );
    assert_eq!(jobs[4].id, last);
    assert_eq!(jobs[0].details.failure, Some(FailureKind::Unsupported));
    assert!(reason(&jobs[0]).contains("inside of 3 others"), "{jobs:?}");
    assert_eq!(site.extractions(), 4, "nothing below d was looked at");
    let titles: Vec<_> = jobs[..4]
        .iter()
        .map(|j| j.details.playlist.clone().unwrap().title.unwrap())
        .collect();
    assert_eq!(titles, ["/watch/c", "/watch/c", "/watch/b", "/watch/a"]);
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    let again = core.list().await.unwrap();
    assert_eq!(again, jobs, "a restart keeps the order");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_contains_itself_ends() {
    let (server, files) = three_files().await;
    let file = files[0].0.clone();
    // a holds itself and b; b holds a.
    let site = Site::new(move |url| {
        let page = |path: &str| link(&url.join(path).unwrap());
        let items = match url.path() {
            "/watch/a" => vec![page("/watch/a"), page("/watch/b"), link(&file)],
            _ => vec![page("/watch/a")],
        };
        list(url, None, items)
    });
    let (_dir, _cfg, core) = start("list-circle", &site).await;
    let top = format!("{}/watch/a", server.base);
    core.add(AddRequest::new(&top)).await.unwrap();
    let jobs = all_end(&core, 3).await;
    assert_eq!(urls(&jobs), [&top, &top, files[0].0.as_str()]);
    for job in &jobs[..2] {
        assert_eq!(job.details.failure, Some(FailureKind::Unsupported));
        assert!(reason(job).contains("contains itself"), "{job:?}");
    }
    assert_eq!(body_of(&jobs[2]), *files[0].1);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_is_to_be_one_fails_and_counts_the_items() {
    let (server, files) = three_files().await;
    let site = site_of("List", links(&files));
    let (_dir, cfg, core) = start("list-single", &site).await;
    let single = |url: String, ask| AddRequest {
        expand: false,
        ask,
        ..AddRequest::new(url)
    };
    let page = format!("{}/watch/list", server.base);
    for ask in [Ask::Never, Ask::Always, Ask::AsSet] {
        let id = core.add(single(page.clone(), ask)).await.unwrap();
        assert_eq!(
            expect_failure(&core, id, FailureKind::Unsupported).await,
            "this link holds 3 items, and each can be downloaded by its own link"
        );
    }
    let (a, b) = (files[0].0.clone(), files[1].0.clone());
    site.set(move |url| post(url, &a, &b, false));
    let id = core.add(single(page, Ask::Never)).await.unwrap();
    let why = expect_failure(&core, id, FailureKind::Unsupported).await;
    assert_eq!(
        why,
        "this link holds 2 items, but only one can be downloaded this way; \
         use an item's own link, if it has one"
    );

    // That stays so after a restart.
    core.shutdown().await.unwrap();
    drop(core);
    let core = Core::spawn(cfg).await.unwrap();
    core.resume(id).await.unwrap();
    expect_failure(&core, id, FailureKind::Unsupported).await;
    assert_eq!(core.list().await.unwrap().len(), 4);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_has_begun_is_not_taken_for_a_list() {
    let server = serve(ServerConfig::new(BIG)).await;
    let (_, files) = three_files().await;
    hold_back(&server);
    let file = server.url();
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())]));
    let (_dir, _cfg, core) = start("list-late", &site).await;
    let id = core
        .add(AddRequest::new(format!("{}/watch/1", server.base)))
        .await
        .unwrap();
    wait_for(&core, id, "progress", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(&core, id, "a pause", is(JobState::Paused)).await;

    let items = links(&files);
    site.set(move |url| list(url, None, items.iter().map(link).collect()));
    core.resume(id).await.unwrap();
    expect_failure(&core, id, FailureKind::FormatGone).await;
    let failed = job(&core, id).await;
    assert_eq!(failed.downloaded, paused.downloaded, "its part is kept");
    core.shutdown().await.unwrap();
}
