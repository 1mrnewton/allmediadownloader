//! A queue of thousands.

#![allow(clippy::unwrap_used)]

mod support;

use std::{collections::HashMap, sync::atomic::Ordering, time::Duration};

use allmedia_core::{AddRequest, Core, CoreEvent, JobId, JobState};
use allmedia_testkit::{ServerConfig, serve};
use support::*;
use tokio::sync::broadcast::error::RecvError;

const JOBS: usize = 5000;

#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_that_moves_does_not_flood_the_events() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    // The server is slow to answer: the first job holds the only slot.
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
    for _ in 0..=JOBS {
        ids.push(core.add(AddRequest::new(server.url())).await.unwrap());
    }
    assert_eq!(job(&core, ids[0]).await.state, JobState::Probing);
    let queue = &ids[1..];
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
