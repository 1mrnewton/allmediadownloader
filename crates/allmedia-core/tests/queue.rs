//! A queue of thousands.

#![allow(clippy::unwrap_used)]

mod support;

use std::{collections::HashMap, sync::atomic::Ordering, time::Duration};

use allmedia_core::{AddRequest, Core, CoreError, CoreEvent, JobId, JobState, JobView};
use allmedia_testkit::{ServerConfig, serve};
use support::*;
use tokio::sync::broadcast::error::RecvError;

const JOBS: usize = 5000;

#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_that_moves_does_not_flood_the_events() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    // The server is slow to answer: the first three jobs find out what their
    // links are, and all others wait for that.
    server
        .state
        .header_delay_ms
        .store(600_000, Ordering::SeqCst);
    let dir = temp_dir("long-queue");
    let mut cfg = config(&dir);
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg).await.unwrap();

    // What a UI knows from events alone. It reads until the last job in the
    // queue is told the place `until` and answers with all places.
    let mut events = core.subscribe();
    let (tx, mut asked) = tokio::sync::mpsc::unbounded_channel::<(JobId, Option<usize>)>();
    let (answer, mut places) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut known: HashMap<JobId, Option<usize>> = HashMap::new();
        let mut waiting_for = None;
        loop {
            tokio::select! {
                Some(ask) = asked.recv() => waiting_for = Some(ask),
                event = events.recv() => match event {
                    Ok(CoreEvent::Added(j) | CoreEvent::Changed(j)) => {
                        known.insert(j.id, j.details.queue_position);
                    }
                    Ok(CoreEvent::Removed(id)) => {
                        known.remove(&id);
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(n)) => {
                        let _ = answer.send(Err(n));
                        return;
                    }
                    Err(RecvError::Closed) => return,
                },
            }
            if let Some((id, place)) = waiting_for
                && known.get(&id) == Some(&place)
            {
                waiting_for = None;
                let _ = answer.send(Ok(known.clone()));
            }
        }
    });

    let mut ids = Vec::new();
    for _ in 0..3 + JOBS {
        ids.push(core.add(AddRequest::new(server.url())).await.unwrap());
    }
    assert_eq!(job(&core, ids[2]).await.state, JobState::Probing);
    let queue = &ids[3..];
    let last = *queue.last().unwrap();

    // The front moves in every way there is, each time moving all behind it.
    for step in 0..5 {
        let place = match step {
            0 => {
                core.pause(queue[0]).await.unwrap();
                Some(JOBS - 1)
            }
            1 => {
                core.resume(queue[0]).await.unwrap();
                Some(JOBS)
            }
            2 => {
                core.remove(queue[0], false).await.unwrap();
                core.remove(queue[1], false).await.unwrap();
                Some(JOBS - 2)
            }
            3 => {
                core.pause_all().await.unwrap();
                None
            }
            _ => {
                core.resume_all().await.unwrap();
                Some(JOBS - 2)
            }
        };
        tx.send((last, place)).unwrap();
        let known = tokio::time::timeout(Duration::from_secs(60), places.recv())
            .await
            .expect("not every job was told its place")
            .unwrap()
            .unwrap_or_else(|n| panic!("the events ran {n} ahead of their reader"));
        for j in core.list().await.unwrap() {
            assert_eq!(known.get(&j.id), Some(&j.details.queue_position));
        }
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn links_added_together_have_one_number_and_their_order() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("batch");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut events = core.subscribe();

    let alone = core.add(AddRequest::new(server.url())).await.unwrap();
    let requests = |links: &[&str]| -> Vec<AddRequest> {
        links.iter().map(|link| AddRequest::new(*link)).collect()
    };
    let link = server.url().to_string();
    let first = core
        .add_many(requests(&[
            &link,
            "magnet:?xt=urn:btih:1",
            &link,
            "nonsense",
        ]))
        .await
        .unwrap();
    assert!(matches!(
        &*first.jobs,
        [
            Ok(_),
            Err(CoreError::InvalidUrl(_)),
            Ok(_),
            Err(CoreError::InvalidUrl(_))
        ]
    ));
    let none = core.add_many(requests(&["nonsense"])).await.unwrap();
    assert!(none.jobs[0].is_err());
    assert!(core.add_many(Vec::new()).await.unwrap().jobs.is_empty());
    let second = core.add_many(requests(&[&link, &link])).await.unwrap();
    assert_ne!(first.number, second.number);

    let (one, two) = (Some(first.number), Some(second.number));
    let mut expected = vec![(alone, None)];
    for (batch, number) in [(first, one), (second, two)] {
        let added = batch.jobs.into_iter().filter_map(Result::ok);
        expected.extend(added.map(|id| (id, number)));
    }
    let listed =
        |jobs: &[JobView]| -> Vec<_> { jobs.iter().map(|j| (j.id, j.details.batch)).collect() };
    assert_eq!(listed(&core.list().await.unwrap()), expected);
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Added(j) = event {
            told.push(j);
        }
    }
    assert_eq!(listed(&told), expected);
    core.shutdown().await.unwrap();

    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(listed(&core.list().await.unwrap()), expected);
    let third = core.add_many(requests(&[&link])).await.unwrap();
    assert!(Some(third.number) > two, "a number of its own");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_of_thousands_does_not_flood_the_events() {
    let dir = temp_dir("large-batch");
    let core = Core::spawn(config(&dir)).await.unwrap();
    // More than the channel holds.
    let mut events = core.subscribe();
    let paused = |n| AddRequest {
        paused: true,
        ..AddRequest::new(format!("http://127.0.0.1:9/{n}"))
    };
    let batch = core.add_many((0..JOBS).map(paused).collect()).await;
    let ids: Vec<_> = batch.unwrap().jobs.into_iter().flatten().collect();
    assert_eq!(ids.len(), JOBS);
    let mut told = Vec::new();
    while told.len() < JOBS {
        let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
        if let CoreEvent::Added(j) = event.unwrap().unwrap() {
            told.push(j.id);
        }
    }
    assert_eq!(told, ids);
    core.shutdown().await.unwrap();
}
