#![allow(clippy::unwrap_used)]

use allmedia_extract::Registry;
use allmedia_store::JobState;
use tokio::sync::broadcast;

use super::*;
use crate::{
    AddRequest, Choice, CoreConfig, Failure, FailureFacts, FailureKind, Unreached,
    actor::{Phase, Run},
    choice::Offer,
    task::{Ended, Internal},
};

/// An actor nobody runs, with a queue for one and `N` jobs in it. Their links
/// have been looked at, and nothing has started yet, and what starts goes nowhere.
async fn with_jobs<const N: usize>() -> (Actor, QueueId, [JobId; N]) {
    let mut config = CoreConfig::new(std::env::temp_dir().join("amd-never-written"));
    config.extractors = Registry::new();
    let mut actor = Actor::load(config, broadcast::channel(1024).0)
        .await
        .unwrap();
    actor.max_active = 1;
    let queue = actor.queues.add(&actor.store, "Q", 1).await.unwrap();
    actor.stop_queue(queue, true).await.unwrap();
    let mut ids = Vec::new();
    for n in 0..N {
        let request = AddRequest {
            queue: Some(queue),
            // On this machine every port is a server of its own.
            ..AddRequest::new(format!("http://127.0.0.1:{}/file.bin", n + 1))
        };
        let id = actor.add(request).await.unwrap();
        actor.is_read(id).await;
        ids.push(id);
    }
    assert!(
        states(&actor)
            .iter()
            .all(|state| *state == JobState::Queued)
    );
    (actor, queue, ids.try_into().unwrap())
}

fn states(actor: &Actor) -> Vec<JobState> {
    actor.views().into_iter().map(|job| job.state).collect()
}

/// The job runs, and the test says when that ends.
async fn run(actor: &mut Actor, id: JobId) {
    let task = tokio::spawn(std::future::pending::<()>());
    actor.jobs.get_mut(&id).unwrap().run = Some(Run {
        generation: u64::MAX,
        task: task.abort_handle(),
        phase: Phase::Probing,
        pause_requested: false,
        is_reading: false,
    });
    actor.set_state(id, JobState::Probing).await;
}

async fn fail(actor: &mut Actor, id: JobId, facts: FailureFacts) {
    let failure = Failure::new(FailureKind::Network, "nobody there").with(facts);
    actor.finished(id, Err(failure.into())).await;
}

async fn fail_unreached(actor: &mut Actor, id: JobId) {
    let link = actor.jobs[&id].rec.url.clone();
    let facts = FailureFacts {
        unreached: Some(Box::new(Unreached {
            server: link.strip_suffix("/file.bin").unwrap().to_owned(),
            ..Unreached::default()
        })),
        ..FailureFacts::default()
    };
    fail(actor, id, facts).await;
}

#[tokio::test]
async fn what_ran_in_a_stopped_queue_goes_on_when_the_network_is_back() {
    use JobState::{Probing, Queued};
    let (mut actor, queue, [a, b, _]) = with_jobs().await;
    actor.stop_queue(queue, false).await.unwrap();
    run(&mut actor, a).await;
    run(&mut actor, b).await;
    actor.stop_queue(queue, true).await.unwrap();
    for id in [a, b] {
        fail_unreached(&mut actor, id).await;
    }
    assert!(actor.taken_places().is_empty(), "they hold no place");
    assert!([a, b].iter().all(|id| actor.jobs[id].waits_for_network()));
    assert!(
        [a, b]
            .iter()
            .all(|id| actor.jobs[id].is_busy(&actor.queues))
    );

    actor.row_facts.network.answered();
    actor.look_around().await;
    // One after the other, for it is a queue for one.
    assert_eq!(states(&actor), [Probing, Queued, Queued]);
    actor.pause(a).await.unwrap();
    actor.schedule().await;
    assert_eq!(states(&actor), [JobState::Paused, Probing, Queued]);
    actor.pause(b).await.unwrap();
    actor.schedule().await;
    assert_eq!(states(&actor)[2], Queued, "it has never run");
}

/// It had failed for want of a network before its queue was stopped.
#[tokio::test]
async fn what_waited_for_the_network_when_its_queue_was_stopped_waits_there() {
    let (mut actor, queue, [a, b]) = with_jobs().await;
    actor.stop_queue(queue, false).await.unwrap();
    for id in [a, b] {
        run(&mut actor, id).await;
    }
    for id in [a, b] {
        fail_unreached(&mut actor, id).await;
    }
    actor.stop_queue(queue, true).await.unwrap();
    actor.row_facts.network.answered();
    actor.look_around().await;
    assert_eq!(states(&actor), [JobState::Queued, JobState::Queued]);
    assert!(!actor.jobs[&a].is_busy(&actor.queues));
}

/// However a run in a stopped queue ends for good: what is put in the queue
/// again after that is a new start.
#[tokio::test]
async fn an_end_is_an_end_in_a_stopped_queue() {
    for end in ["failed", "complete", "asks"] {
        let (mut actor, queue, [id]) = with_jobs().await;
        actor.stop_queue(queue, false).await.unwrap();
        run(&mut actor, id).await;
        actor.stop_queue(queue, true).await.unwrap();
        assert!(actor.jobs[&id].is_to_end);
        match end {
            "failed" => {
                fail(&mut actor, id, FailureFacts::default()).await;
                actor.resume(id).await.unwrap();
            }
            // More files are wanted of a torrent that was complete.
            "complete" => {
                actor.jobs.get_mut(&id).unwrap().run = None;
                actor.set_state(id, JobState::Completed).await;
                actor.set_state(id, JobState::Queued).await;
            }
            _ => {
                let offered = Internal::Offered {
                    id,
                    generation: u64::MAX,
                    offer: Offer::default(),
                    list_len: None,
                };
                actor.internal(offered).await;
                assert!(actor.jobs[&id].awaits_choice());
                assert!(!actor.jobs[&id].is_busy(&actor.queues));
                let choice = Choice::Selector("b".into());
                actor.choose(id, choice).await.unwrap();
            }
        }
        actor.schedule().await;
        assert_eq!(states(&actor), [JobState::Queued], "{end}");
        actor.start_now(id).await.unwrap();
        actor.schedule().await;
        assert_eq!(states(&actor), [JobState::Probing], "{end}");
    }
}

/// The pause has not come through when it is taken back. It is one all the
/// same, and the same whether the queue was stopped before it or after.
#[tokio::test]
async fn a_pause_that_was_taken_back_is_an_end_too() {
    for is_stopped_first in [true, false] {
        let (mut actor, queue, [id]) = with_jobs().await;
        actor.stop_queue(queue, false).await.unwrap();
        run(&mut actor, id).await;
        let of_job = actor.jobs.get_mut(&id).unwrap().run.as_mut();
        of_job.unwrap().phase = Phase::Starting;
        if is_stopped_first {
            actor.stop_queue(queue, true).await.unwrap();
            actor.pause(id).await.unwrap();
        } else {
            actor.pause(id).await.unwrap();
            actor.stop_queue(queue, true).await.unwrap();
        }
        actor.resume(id).await.unwrap();
        actor.finished(id, Ok(Ended::Paused(None))).await;
        assert_eq!(states(&actor), [JobState::Queued], "{is_stopped_first}");
    }
}

#[tokio::test]
async fn a_job_that_fails_as_it_starts_leaves_its_place_to_the_next_of_its_queue() {
    use JobState::{Probing, Queued};
    let (mut actor, queue, ids) = with_jobs::<4>().await;
    // The second is in the main queue, which has no other.
    actor
        .queues
        .stop(&actor.store, QueueId::MAIN, true)
        .await
        .unwrap();
    actor
        .move_to_queue(vec![ids[1]], QueueId::MAIN)
        .await
        .unwrap();
    // A selector of another version of the app.
    for id in [ids[0], ids[1]] {
        actor.jobs.get_mut(&id).unwrap().meta.selector = Some("b[height<=".into());
    }
    actor.stop_queue(QueueId::MAIN, false).await.unwrap();
    actor.stop_queue(queue, false).await.unwrap();
    actor.schedule().await;
    let states = states(&actor);
    assert!(matches!(states[0], JobState::Failed { .. }), "{states:?}");
    assert!(matches!(states[1], JobState::Failed { .. }), "{states:?}");
    assert_eq!(states[2..], [Probing, Queued]);
}
