//! Several queues, each with its own number of downloads at once.
//!
//! Every file is held by the server until the test lets it go, so what runs
//! stays as it is for as long as a test looks. What the core has started, it
//! has started before it answers the next question. Only the look at a link,
//! which needs no place, is waited for (`Setup::settle`): then nothing else is
//! needed to see that a job does not start.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Ask, Change, Core, CoreConfig, CoreError, CoreEvent, CoreHandle, DiskProblem,
    FailureKind, JobId, JobState, JobView, MAX_QUEUE_NAME, MAX_QUEUES, Queue, QueueChange, QueueId,
    QueueProblem,
    settings::{Days, Slot, Time},
};
use allmedia_testkit::{Gate, RequestRecord, Server, ServerConfig, serve};
use rusqlite::Connection;
use support::{clock::Fed, torrents::Torrent, *};
use tokio::{sync::broadcast::error::RecvError, time::Instant};

const MAIN: QueueId = QueueId::MAIN;

fn runs(job: &JobView) -> bool {
    matches!(job.state, JobState::Downloading | JobState::Finalizing)
}

/// What a UI knows from events alone.
#[derive(Default)]
struct Told {
    jobs: HashMap<JobId, JobView>,
    queues: Vec<Arc<[Queue]>>,
    /// Each time a job began to run.
    starts: Vec<JobId>,
    /// The most that ran at once in each queue.
    most: HashMap<QueueId, usize>,
}

impl Told {
    /// Whether the events have told of the jobs what the list says.
    fn is(&self, jobs: &[JobView]) -> bool {
        let of = |job: &JobView| {
            let details = &job.details;
            (details.queue, details.queue_position, runs(job))
        };
        let is_known = |job: &JobView| self.jobs.get(&job.id).map(of) == Some(of(job));
        self.jobs.len() == jobs.len() && jobs.iter().all(is_known)
    }

    fn hear(&mut self, event: CoreEvent) {
        match event {
            CoreEvent::Added(job) | CoreEvent::Changed(job) => {
                let before = self.jobs.insert(job.id, job.clone());
                if runs(&job) && !before.as_ref().is_some_and(runs) {
                    self.starts.push(job.id);
                }
                let queue = job.details.queue;
                let in_it = |j: &&JobView| runs(j) && j.details.queue == queue;
                let now = self.jobs.values().filter(in_it).count();
                let most = self.most.entry(queue).or_default();
                *most = now.max(*most);
            }
            CoreEvent::Removed(id) => {
                self.jobs.remove(&id);
            }
            CoreEvent::Queues(queues) => self.queues.push(queues),
            _ => {}
        }
    }
}

/// A core, a server whose files it holds, and somebody who listens.
struct Setup {
    dir: TestDir,
    server: Server,
    gates: HashMap<JobId, Gate>,
    config: CoreConfig,
    core: CoreHandle,
    told: Arc<Mutex<Told>>,
}

impl Setup {
    /// So many run at once in the main queue.
    async fn new(name: &str, main: usize) -> Self {
        Self::with(name, main, |_| ()).await
    }

    async fn with(name: &str, main: usize, change: impl FnOnce(&mut CoreConfig)) -> Self {
        let dir = temp_dir(name);
        let mut config = config(&dir);
        config.database = Some(dir.join("amd.sqlite3"));
        config.connections = Some(1);
        config.max_active = Some(main);
        change(&mut config);
        let core = Core::spawn(config.clone()).await.unwrap();
        Self {
            dir,
            server: serve(ServerConfig::new(KIB)).await,
            gates: HashMap::new(),
            told: listen(&core),
            config,
            core,
        }
    }

    /// A file of its own, which is held, for the queue.
    fn file(&self, name: &str, queue: QueueId) -> (AddRequest, Gate) {
        let path = format!("/{name}.bin");
        self.server.add_file(&path, 64 * KIB, "\"1\"");
        let request = AddRequest {
            queue: Some(queue),
            ..AddRequest::new(self.server.url_for(&path))
        };
        (request, self.server.hold(&path, 0))
    }

    async fn add(&mut self, name: &str, queue: QueueId) -> JobId {
        let (request, gate) = self.file(name, queue);
        let id = self.core.add(request).await.unwrap();
        self.gates.insert(id, gate);
        self.settle().await;
        id
    }

    /// Waits until no link is looked at any more, for a download or for one to
    /// come.
    async fn settle(&self) {
        let is_looked_at = is(JobState::Probing);
        wait_for_list(&self.core, "the looks at the links", |jobs| {
            !jobs.iter().any(&is_looked_at)
        })
        .await;
    }

    async fn add_all<const N: usize>(&mut self, name: &str, queue: QueueId) -> [JobId; N] {
        let mut ids = Vec::new();
        for n in 0..N {
            ids.push(self.add(&format!("{name}{n}"), queue).await);
        }
        ids.try_into().unwrap()
    }

    /// Lets the server send a file, and waits until the job has it.
    async fn complete(&self, id: JobId) {
        self.gates[&id].open();
        wait_for(&self.core, id, "the end", is(JobState::Completed)).await;
    }

    /// The list, with the places of the waiting jobs as they are to be.
    async fn list(&self) -> Vec<JobView> {
        let jobs = self.core.list().await.unwrap();
        let mut places: HashMap<QueueId, usize> = HashMap::new();
        for job in &jobs {
            let place = (job.state == JobState::Queued).then(|| {
                let place = places.entry(job.details.queue).or_default();
                *place += 1;
                *place
            });
            assert_eq!(job.details.queue_position, place, "{jobs:#?}");
        }
        jobs
    }

    /// What runs in a queue and what waits there, both in the order of the
    /// list. Whoever only listens comes to know the same.
    async fn is_in(&self, queue: QueueId) -> (Vec<JobId>, Vec<JobId>) {
        self.settle().await;
        let jobs = self.list().await;
        let of = |fits: fn(&JobView) -> bool| {
            let here = jobs.iter().filter(|j| j.details.queue == queue && fits(j));
            here.map(|j| j.id).collect()
        };
        let found = (of(runs), of(|j| j.state == JobState::Queued));
        let deadline = Instant::now() + LONGEST_WAIT;
        // What runs may go on meanwhile, so the list is a new one each time.
        loop {
            let jobs = self.list().await;
            if self.told.lock().unwrap().is(&jobs) {
                break;
            }
            assert!(Instant::now() < deadline, "the events say something else");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        found
    }

    async fn queue(&self, id: QueueId) -> Queue {
        let queues = self.core.queues().await.unwrap();
        queues.iter().find(|queue| queue.id == id).unwrap().clone()
    }

    async fn restart(&mut self) {
        self.core.shutdown().await.unwrap();
        self.start_again().await;
    }

    /// Once the core has stopped.
    async fn start_again(&mut self) {
        self.core = Core::spawn(self.config.clone()).await.unwrap();
        self.told = listen(&self.core);
        let jobs = self.core.list().await.unwrap();
        let known = jobs.into_iter().map(|job| (job.id, job));
        // What was told before it listened is no news.
        let mut told = self.told.lock().unwrap();
        for (id, job) in known {
            told.jobs.entry(id).or_insert(job);
        }
    }

    /// What another core finds if this one is killed now: the queues, and the
    /// queue of each job.
    async fn after_a_kill(&self) -> (Arc<[Queue]>, Vec<(JobId, QueueId)>) {
        let left = self.dir.join("killed.sqlite3");
        let _ = std::fs::remove_file(&left);
        self.sql(&format!("VACUUM INTO '{}'", left.display()));
        let mut config = self.config.clone();
        config.database = Some(left);
        config.resume_on_start = false;
        let core = Core::spawn(config).await.unwrap();
        let found = (core.queues().await.unwrap(), places(&core).await);
        core.shutdown().await.unwrap();
        found
    }

    /// Nothing is lost if the core is killed now.
    async fn is_saved(&self) {
        let now = (self.core.queues().await.unwrap(), places(&self.core).await);
        assert_eq!(self.after_a_kill().await, now);
    }

    fn sql(&self, text: &str) {
        let db = Connection::open(self.config.database.as_deref().unwrap()).unwrap();
        db.execute_batch(text).unwrap();
    }
}

fn listen(core: &CoreHandle) -> Arc<Mutex<Told>> {
    let told = Arc::new(Mutex::new(Told::default()));
    let (mut events, hears) = (core.subscribe(), told.clone());
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => hears.lock().unwrap().hear(event),
                Err(RecvError::Closed) => return,
                Err(RecvError::Lagged(n)) => panic!("{n} events too many"),
            }
        }
    });
    told
}

async fn places(core: &CoreHandle) -> Vec<(JobId, QueueId)> {
    let jobs = core.list().await.unwrap();
    jobs.iter().map(|j| (j.id, j.details.queue)).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_queue_fills_its_own_places_in_the_order_of_its_list() {
    let mut s = Setup::new("queues-two", 3).await;
    let one = s.core.add_queue("One", 1).await.unwrap();
    let two = s.core.add_queue("Two", 2).await.unwrap();
    let (mut a, mut b) = (Vec::new(), Vec::new());
    // Mixed in the list.
    for n in 0..7 {
        if n > 0 {
            a.push(s.add(&format!("a{n}"), one).await);
        }
        b.push(s.add(&format!("b{n}"), two).await);
    }
    assert_eq!(s.is_in(one).await, (a[..1].to_vec(), a[1..].to_vec()));
    assert_eq!(s.is_in(two).await, (b[..2].to_vec(), b[2..].to_vec()));
    assert_eq!((a.len(), b.len()), (6, 7), "five wait in each");

    // One ends, and the next of its own queue takes the place.
    s.complete(a[0]).await;
    assert_eq!(s.is_in(one).await, (a[1..2].to_vec(), a[2..].to_vec()));
    assert_eq!(s.is_in(two).await, (b[..2].to_vec(), b[2..].to_vec()));
    s.complete(b[1]).await;
    assert_eq!(s.is_in(one).await, (a[1..2].to_vec(), a[2..].to_vec()));
    assert_eq!(s.is_in(two).await, (vec![b[0], b[2]], b[3..].to_vec()));
    // What the others do is nothing to the main one.
    let c = s.add("c", MAIN).await;
    assert_eq!(s.is_in(MAIN).await, (vec![c], vec![]));

    for id in a[1..].iter().chain([&b[0]]).chain(&b[2..]).chain([&c]) {
        s.complete(*id).await;
    }
    s.is_in(MAIN).await;
    let told = s.told.lock().unwrap();
    assert_eq!((told.most[&one], told.most[&two]), (1, 2));
    let started = |ids: &[JobId]| -> Vec<JobId> {
        let starts = told.starts.iter().filter(|id| ids.contains(id));
        starts.copied().collect()
    };
    assert_eq!((started(&a), started(&b)), (a, b));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_queue_lets_its_running_job_end_and_starts_nothing() {
    let mut s = Setup::new("queues-stopped", 1).await;
    let night = s.core.add_queue("Night", 1).await.unwrap();
    for queue in [night, MAIN] {
        let [a, b, c, d] = s
            .add_all(if queue == MAIN { "m" } else { "n" }, queue)
            .await;
        s.core.stop_queue(queue).await.unwrap();
        // Once more is no fault.
        s.core.stop_queue(queue).await.unwrap();
        assert!(s.queue(queue).await.is_stopped);
        assert_eq!(s.is_in(queue).await, (vec![a], vec![b, c, d]));
        s.complete(a).await;
        assert_eq!(s.is_in(queue).await, (vec![], vec![b, c, d]));

        // The jobs are paused and resumed, and the queue stays as it is.
        s.core.pause_all().await.unwrap();
        assert_eq!(s.is_in(queue).await, (vec![], vec![]));
        s.core.resume_all().await.unwrap();
        assert!(s.queue(queue).await.is_stopped);
        assert_eq!(s.is_in(queue).await, (vec![], vec![b, c, d]));
        s.is_saved().await;
        s.restart().await;
        assert!(s.queue(queue).await.is_stopped);
        assert_eq!(s.is_in(queue).await, (vec![], vec![b, c, d]));

        s.core.start_queue(queue).await.unwrap();
        assert_eq!(s.is_in(queue).await, (vec![b], vec![c, d]));
        s.complete(b).await;
        assert_eq!(s.is_in(queue).await, (vec![c], vec![d]));
        s.complete(c).await;
        s.complete(d).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_is_started_by_hand_needs_no_place_and_no_running_queue() {
    let mut s = Setup::new("queues-by-hand", 1).await;
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let [a, b, c, d, e] = s.add_all("q", q).await;
    // In a full queue. It takes a place there all the same.
    s.core.start_now(c).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![a, c], vec![b, d, e]));
    s.complete(a).await;
    assert_eq!(s.is_in(q).await, (vec![c], vec![b, d, e]));
    s.complete(c).await;
    assert_eq!(s.is_in(q).await, (vec![b], vec![d, e]));

    // In a stopped one, also over a restart. The other one waits then.
    s.core.stop_queue(q).await.unwrap();
    s.core.start_now(e).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![b, e], vec![d]));
    s.restart().await;
    assert_eq!(s.is_in(q).await, (vec![e], vec![b, d]));
    // Until the user pauses it. Then it waits like the others.
    s.core.pause(e).await.unwrap();
    wait_for(&s.core, e, "the pause", is(JobState::Paused)).await;
    s.core.resume(e).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![], vec![b, d, e]));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_moves_to_another_queue_without_being_interrupted() {
    let mut s = Setup::new("queues-move", 1).await;
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let [m0, m1, m2] = s.add_all("m", MAIN).await;
    let [q0, q1] = s.add_all("q", q).await;
    let downloads = is(JobState::Downloading);
    wait_for(&s.core, m0, "the download", &downloads).await;
    // It looks at the link first. The last that it asks for is the file.
    let asked = || s.server.state.requests_to("/m0.bin");
    let is_last = |r: &RequestRecord| r.header("range") == Some("bytes=0-65535");
    wait_until("the request", || asked().last().is_some_and(is_last)).await;
    let before = asked().len();

    // Into a full one. It makes room where it was.
    s.core.move_to_queue(vec![m0], q).await.unwrap();
    assert_eq!(s.is_in(MAIN).await, (vec![m1], vec![m2]));
    assert_eq!(s.is_in(q).await, (vec![m0, q0], vec![q1]));
    s.is_saved().await;
    // There is one too many there, so the next end frees no place.
    s.complete(q0).await;
    assert_eq!(s.is_in(q).await, (vec![m0], vec![q1]));
    assert!(downloads(&job(&s.core, m0).await));
    // One that waits stands where it is in the list, before what came later.
    s.core.move_to_queue(vec![m2, m2], q).await.unwrap();
    assert_eq!(s.is_in(MAIN).await, (vec![m1], vec![]));
    assert_eq!(s.is_in(q).await, (vec![m0], vec![m2, q1]));
    s.complete(m0).await;
    assert_eq!(s.is_in(q).await, (vec![m2], vec![q1]));
    assert_eq!(asked().len(), before);

    // What is complete can move too, and nothing if one of them is not there.
    s.core.move_to_queue(vec![q0], MAIN).await.unwrap();
    assert_eq!(job(&s.core, q0).await.details.queue, MAIN);
    s.core.remove(m0, false).await.unwrap();
    let before = places(&s.core).await;
    let moved = s.core.move_to_queue(vec![q1, m0], MAIN).await;
    assert!(matches!(moved, Err(CoreError::NoSuchJob(id)) if id == m0));
    let nowhere = QueueId::new_id();
    let moved = s.core.move_to_queue(vec![q1], nowhere).await;
    assert!(matches!(moved, Err(CoreError::NoSuchQueue(id)) if id == nowhere));
    assert_eq!(places(&s.core).await, before);

    // Into a stopped one: what runs goes on to its end there.
    s.core.stop_queue(q).await.unwrap();
    let m3 = s.add("m3", MAIN).await;
    s.core.move_to_queue(vec![m1, m3], q).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![m1, m2], vec![q1, m3]));
    s.complete(m1).await;
    s.complete(m2).await;
    assert_eq!(s.is_in(q).await, (vec![], vec![q1, m3]));
    // And out of it, where there is room.
    s.core.move_to_queue(vec![m3], MAIN).await.unwrap();
    assert_eq!(s.is_in(MAIN).await, (vec![m3], vec![]));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_jobs_of_a_deleted_queue_go_to_the_main_one() {
    let mut s = Setup::new("queues-delete", 1).await;
    let q = s.core.add_queue("Q", 2).await.unwrap();
    let [q0, q1, q2] = s.add_all("q", q).await;
    let [m0, m1] = s.add_all("m", MAIN).await;
    let q3 = s.add("q3", q).await;
    assert_eq!(s.is_in(q).await, (vec![q0, q1], vec![q2, q3]));

    s.core.delete_queue(q).await.unwrap();
    assert_eq!(s.is_in(MAIN).await, (vec![q0, q1, m0], vec![q2, m1, q3]));
    assert_eq!(s.is_in(q).await, (vec![], vec![]));
    let queues = s.core.queues().await.unwrap();
    assert_eq!(queues.len(), 1);
    assert_eq!(s.told.lock().unwrap().queues.last(), Some(&queues));
    s.is_saved().await;
    // Nothing starts until there is room again.
    s.complete(q0).await;
    s.complete(m0).await;
    assert_eq!(s.is_in(MAIN).await, (vec![q1], vec![q2, m1, q3]));
    s.complete(q1).await;
    assert_eq!(s.is_in(MAIN).await, (vec![q2], vec![m1, q3]));

    let is_gone = |result| matches!(result, Err(CoreError::NoSuchQueue(id)) if id == q);
    assert!(is_gone(s.core.delete_queue(q).await));
    assert!(is_gone(s.core.stop_queue(q).await));
    assert!(is_gone(s.core.start_queue(q).await));
    assert!(is_gone(
        s.core.change_queue(q, QueueChange::default()).await
    ));
    let (request, _) = s.file("late", q);
    assert!(is_gone(s.core.add(request).await.map(|_| ())));
    assert_eq!(s.list().await.len(), 6);

    // What ran in a stopped one goes to its end in one that is stopped too.
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let [r0, r1] = s.add_all("r", q).await;
    s.core.stop_queue(q).await.unwrap();
    s.core.stop_queue(MAIN).await.unwrap();
    s.core.delete_queue(q).await.unwrap();
    assert_eq!(s.is_in(MAIN).await, (vec![q2, r0], vec![m1, q3, r1]));
    s.complete(r0).await;
    s.complete(q2).await;
    assert_eq!(s.is_in(MAIN).await, (vec![], vec![m1, q3, r1]));
    s.core.shutdown().await.unwrap();
}

/// The database refuses it, and then nobody is told that it is done.
#[tokio::test(flavor = "multi_thread")]
async fn what_can_not_be_saved_has_not_changed() {
    let mut s = Setup::new("queues-refused", 1).await;
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let [q0, q1] = s.add_all("q", q).await;
    let m = s.add("m", MAIN).await;
    s.is_in(q).await;
    let queues = s.core.queues().await.unwrap();
    s.sql(
        "CREATE TRIGGER a BEFORE INSERT ON queues BEGIN SELECT RAISE(ABORT, 'no'); END;
         CREATE TRIGGER b BEFORE UPDATE ON queues BEGIN SELECT RAISE(ABORT, 'no'); END;
         CREATE TRIGGER c BEFORE DELETE ON queues BEGIN SELECT RAISE(ABORT, 'no'); END;
         CREATE TRIGGER d BEFORE UPDATE OF queue ON jobs WHEN NEW.queue IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'no'); END;
         CREATE TRIGGER e BEFORE INSERT ON settings BEGIN SELECT RAISE(ABORT, 'no'); END;",
    );
    let change = QueueChange {
        at_once: Some(2),
        ..QueueChange::default()
    };
    let told = s.told.lock().unwrap().queues.len();
    let core = &s.core;
    for (what, result) in [
        ("add", core.add_queue("R", 1).await.map(|_| ())),
        ("change", core.change_queue(q, change).await),
        ("stop", core.stop_queue(q).await),
        ("stop the main one", core.stop_queue(MAIN).await),
        ("delete", core.delete_queue(q).await),
        ("move", core.move_to_queue(vec![m], q).await),
    ] {
        assert!(matches!(result, Err(CoreError::Store(_))), "{what}");
        assert_eq!(core.queues().await.unwrap(), queues, "{what}");
        assert_eq!(s.is_in(q).await, (vec![q0], vec![q1]), "{what}");
        assert_eq!(s.is_in(MAIN).await, (vec![m], vec![]), "{what}");
        s.is_saved().await;
    }
    assert_eq!(s.told.lock().unwrap().queues.len(), told);
    s.sql("DROP TRIGGER c");
    s.core.delete_queue(q).await.unwrap();
    s.is_saved().await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn queues_and_their_jobs_are_there_after_a_kill_and_a_restart() {
    let mut s = Setup::new("queues-kept", 2).await;
    let films = s.core.add_queue("  Films ", 1).await.unwrap();
    s.is_saved().await;
    let music = s.core.add_queue("Music", 10).await.unwrap();
    let [f0, f1] = s.add_all("f", films).await;
    let m = s.add("m", MAIN).await;
    s.is_saved().await;
    s.core.move_to_queue(vec![f1, m], music).await.unwrap();
    s.is_saved().await;
    let change = QueueChange {
        name: Some("Movies".into()),
        at_once: Some(3),
    };
    s.core.change_queue(films, change).await.unwrap();
    s.core.stop_queue(music).await.unwrap();
    s.core.stop_queue(MAIN).await.unwrap();
    s.is_saved().await;

    let before = s.core.queues().await.unwrap();
    let facts = before
        .iter()
        .map(|q| (q.id, &*q.name, q.at_once, q.is_stopped));
    assert_eq!(
        facts.collect::<Vec<_>>(),
        [
            (MAIN, "", 2, true),
            (films, "Movies", 3, false),
            (music, "Music", 10, true),
        ]
    );
    let is_told = || s.told.lock().unwrap().queues.last() == Some(&before);
    wait_until("the event", is_told).await;
    s.restart().await;
    assert_eq!(s.core.queues().await.unwrap(), before);
    assert_eq!(s.is_in(films).await, (vec![f0], vec![]));
    // They ran to their end there, but not over a restart.
    assert_eq!(s.is_in(music).await, (vec![], vec![f1, m]));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_queue_that_exists_a_job_is_in_the_main_one() {
    let mut s = Setup::new("queues-older", 1).await;
    let [a, b] = s.add_all("a", MAIN).await;
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let c = s.add("c", q).await;
    s.core.shutdown().await.unwrap();
    // Somebody has deleted the queue alone.
    s.sql("DELETE FROM queues");
    s.start_again().await;
    assert_eq!(s.is_in(MAIN).await, (vec![a], vec![b, c]));

    // A database as the version before had it.
    s.core.shutdown().await.unwrap();
    s.sql("DROP TABLE queues; ALTER TABLE jobs DROP COLUMN queue; PRAGMA user_version = 2;");
    s.start_again().await;
    assert_eq!(s.is_in(MAIN).await, (vec![a], vec![b, c]));
    assert_eq!(s.core.queues().await.unwrap().len(), 1);
    let q = s.core.add_queue("Q", 1).await.unwrap();
    s.core.move_to_queue(vec![c], q).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![c], vec![]));
    s.is_saved().await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_no_queue_can_be_is_refused_and_changes_nothing() {
    use QueueProblem::{AtOnce, HiddenCharacter, LongName, NoName, SameName, TooMany};
    let s = Setup::new("queues-rules", 2).await;
    let core = &s.core;
    let films = core.add_queue("Films", 1).await.unwrap();
    let longest = "ü".repeat(MAX_QUEUE_NAME);
    let other = core.add_queue(&format!(" {longest} "), 10).await.unwrap();
    assert_eq!(s.queue(other).await.name, longest);
    let before = core.queues().await.unwrap();
    let is = |result: Result<(), CoreError>, problem| {
        let is_it = matches!(&result, Err(CoreError::InvalidQueue(found)) if *found == problem);
        assert!(is_it, "{problem:?}: {result:?}");
        assert!(!result.unwrap_err().to_string().is_empty());
    };
    let change = |name: Option<&str>, at_once| QueueChange {
        name: name.map(str::to_owned),
        at_once,
    };
    let long = format!("{longest}x");
    for (name, problem) in [
        (" \t", NoName),
        (&*long, LongName),
        ("A\u{200B}", HiddenCharacter),
        ("A\nB", HiddenCharacter),
        (" fILMS ", SameName),
    ] {
        is(core.add_queue(name, 1).await.map(|_| ()), problem);
        // Nor does the number change then.
        is(
            core.change_queue(other, change(Some(name), Some(2))).await,
            problem,
        );
    }
    for number in [0, 11, u32::MAX] {
        is(core.add_queue("New", number).await.map(|_| ()), AtOnce);
        is(
            core.change_queue(films, change(Some("New"), Some(number)))
                .await,
            AtOnce,
        );
    }
    for refused in [
        core.change_queue(MAIN, change(Some("Main"), None)).await,
        core.change_queue(MAIN, change(None, Some(3))).await,
        core.delete_queue(MAIN).await,
    ] {
        assert!(
            matches!(refused, Err(CoreError::NotAllowed(_))),
            "{refused:?}"
        );
    }
    assert_eq!(core.queues().await.unwrap(), before);
    s.is_saved().await;

    // Its own name in other letters is no other queue's.
    core.change_queue(films, change(Some("FILMS"), None))
        .await
        .unwrap();
    assert_eq!(s.queue(films).await.name, "FILMS");
    for n in before.len()..MAX_QUEUES {
        core.add_queue(&format!("Q{n}"), 1).await.unwrap();
    }
    let all = core.queues().await.unwrap();
    assert_eq!(all.len(), 20);
    is(core.add_queue("One more", 1).await.map(|_| ()), TooMany);
    assert_eq!(core.queues().await.unwrap(), all);
    core.delete_queue(films).await.unwrap();
    core.add_queue("films", 1).await.unwrap();
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn another_number_counts_at_once_and_stops_nothing() {
    let mut s = Setup::with("queues-number", 1, |config| config.max_active = None).await;
    s.core.set_max_active(1).await.unwrap();
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let [q0, q1, q2] = s.add_all("q", q).await;
    let [m0, m1, m2] = s.add_all("m", MAIN).await;
    let at_once = |n| QueueChange {
        at_once: Some(n),
        ..QueueChange::default()
    };
    s.core.change_queue(q, at_once(2)).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![q0, q1], vec![q2]));
    assert_eq!(s.is_in(MAIN).await, (vec![m0], vec![m1, m2]));
    s.core.change_queue(q, at_once(1)).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![q0, q1], vec![q2]));
    s.complete(q0).await;
    assert_eq!(s.is_in(q).await, (vec![q1], vec![q2]));

    // That of the main one is the setting, and is told like the others.
    let more = Change::DownloadsAtOnce(2);
    s.core.change_setting(more).await.unwrap();
    assert_eq!(s.is_in(MAIN).await, (vec![m0, m1], vec![m2]));
    assert_eq!(s.is_in(q).await, (vec![q1], vec![q2]));
    let queues = s.core.queues().await.unwrap();
    assert_eq!((queues[0].id, queues[0].at_once), (MAIN, 2));
    let is_told = || s.told.lock().unwrap().queues.last() == Some(&queues);
    wait_until("the event", is_told).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_items_of_a_list_go_into_its_queue() {
    let server = serve(ServerConfig::new(KIB)).await;
    let files: Vec<_> = (0..3)
        .map(|n| server.url_for(&format!("/{n}.bin")))
        .collect();
    let _gates: Vec<_> = files.iter().map(|url| server.hold(url.path(), 0)).collect();
    for file in &files {
        server.add_file(file.path(), 64 * KIB, "\"1\"");
    }
    let links: Vec<_> = files.iter().map(link).collect();
    let site = Site::new(move |url| list(url, Some("List"), links.clone()));
    let extractors = site.registry();
    let s = Setup::with("queues-list", 3, |config| config.extractors = extractors).await;
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let request = |path: &str| AddRequest {
        queue: Some(q),
        ..AddRequest::new(format!("https://site.example/watch/{path}"))
    };
    s.core.add(request("a")).await.unwrap();
    wait_for_list(&s.core, "the items", |jobs| jobs.len() == 3).await;
    let (running, waiting) = s.is_in(q).await;
    assert_eq!((running.len(), waiting.len()), (1, 2));
    s.is_saved().await;

    // In one that was stopped while the list was read they wait.
    s.core.delete_queue(q).await.unwrap();
    s.core.pause_all().await.unwrap();
    let are_paused = |jobs: &[JobView]| jobs.iter().all(is(JobState::Paused));
    wait_for_list(&s.core, "the pause", are_paused).await;
    site.go_silent(true);
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let request = AddRequest {
        queue: Some(q),
        ..request("b")
    };
    let of_list = s.core.add(request).await.unwrap();
    s.core.stop_queue(q).await.unwrap();
    assert_eq!(job(&s.core, of_list).await.state, JobState::Probing);
    // The look that began stays without an answer. By hand there is another.
    site.go_silent(false);
    s.core.pause(of_list).await.unwrap();
    s.core.start_now(of_list).await.unwrap();
    wait_for_list(&s.core, "the items", |jobs| jobs.len() == 6).await;
    let (running, waiting) = s.is_in(q).await;
    assert_eq!((running.len(), waiting.len()), (0, 3));
    s.core.shutdown().await.unwrap();
}

/// Midnight of some day, by a clock that shows UTC. Downloads run from 10:00
/// to 14:00.
const MIDNIGHT: i64 = 1_799_971_200;
const HOUR: i64 = 60 * 60;

async fn with_times(name: &str, site: &Site) -> (Setup, Fed) {
    let clock = Fed::new(MIDNIGHT + 12 * HOUR, |_| 0);
    let s = Setup::with(name, 3, |config| {
        config.extractors = site.registry();
        config.timetable = true;
        config.clock = Arc::new(clock.clone());
    })
    .await;
    let times = Slot {
        days: Days::EVERY,
        start: Time::parse("10:00").unwrap(),
        stop: Time::parse("14:00").unwrap(),
        limit: None,
    };
    for change in [Change::Times(vec![times]), Change::Scheduled(true)] {
        s.core.change_setting(change).await.unwrap();
    }
    (s, clock)
}

fn watch(path: &str, queue: QueueId) -> AddRequest {
    AddRequest {
        queue: Some(queue),
        ..AddRequest::new(format!("https://site.example/watch/{path}"))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_ran_when_its_queue_was_stopped_goes_on_when_it_is_time_again() {
    let site = Site::new(|_| unreachable!());
    let (mut s, clock) = with_times("queues-times", &site).await;
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let [a, b] = s.add_all("a", q).await;
    s.core.stop_queue(q).await.unwrap();
    for day in 1..3 {
        clock
            .pass_to(MIDNIGHT + (day - 1) * 24 * HOUR + 15 * HOUR)
            .await;
        wait_for(&s.core, a, "the stop", is(JobState::Queued)).await;
        assert_eq!(s.is_in(q).await, (vec![], vec![a, b]));
        clock.pass_to(MIDNIGHT + day * 24 * HOUR + 11 * HOUR).await;
        assert_eq!(s.is_in(q).await, (vec![a], vec![b]));
    }
    // That is over when the user pauses it, and in another queue.
    s.core.pause(a).await.unwrap();
    wait_for(&s.core, a, "the pause", is(JobState::Paused)).await;
    s.core.resume(a).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![], vec![a, b]));
    s.core.start_queue(q).await.unwrap();
    s.core.stop_queue(q).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![a], vec![b]));
    clock.pass_to(MIDNIGHT + 63 * HOUR).await;
    wait_for(&s.core, a, "the stop", is(JobState::Queued)).await;
    let other = s.core.add_queue("Other", 1).await.unwrap();
    s.core.stop_queue(other).await.unwrap();
    s.core.move_to_queue(vec![a], other).await.unwrap();
    clock.pass_to(MIDNIGHT + 3 * 24 * HOUR + 11 * HOUR).await;
    assert_eq!(s.is_in(other).await, (vec![], vec![a]));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_that_is_taken_back_at_once_ends_it_in_a_stopped_queue() {
    let mut s = Setup::new("queues-pause", 1).await;
    let a = s.add("a", MAIN).await;
    wait_for(&s.core, a, "the download", is(JobState::Downloading)).await;
    s.core.stop_queue(MAIN).await.unwrap();
    // The download may not have stopped yet when the user has second thoughts.
    let (pause, resume) = tokio::join!(s.core.pause(a), s.core.resume(a));
    pause.unwrap();
    resume.unwrap();
    wait_for(&s.core, a, "the stop", is(JobState::Queued)).await;
    assert_eq!(s.is_in(MAIN).await, (vec![], vec![a]));
    s.core.start_queue(MAIN).await.unwrap();
    s.complete(a).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_job_waits_like_the_others_when_it_is_resumed_in_a_stopped_queue() {
    let mut s = Setup::new("queues-failed", 1).await;
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let [a, b] = s.add_all("a", q).await;
    wait_for(&s.core, a, "the download", is(JobState::Downloading)).await;
    s.core.stop_queue(q).await.unwrap();
    // Its link is dead.
    s.server.expire("/a0.bin");
    s.gates[&a].open();
    wait_for_failure(&s.core, a).await;
    assert_eq!(s.is_in(q).await, (vec![], vec![b]));
    s.server.add_file("/a0.bin", 64 * KIB, "\"1\"");
    s.core.resume(a).await.unwrap();
    assert_eq!(s.is_in(q).await, (vec![], vec![a, b]));
    s.core.start_now(a).await.unwrap();
    wait_for(&s.core, a, "the end", is(JobState::Completed)).await;
    assert_eq!(s.is_in(q).await, (vec![], vec![b]));
    s.core.shutdown().await.unwrap();
}

/// In a queue for one, whatever of these comes first leaves the place to the
/// next. A job that waits for the network is in `src/queues/actor_tests.rs`.
#[tokio::test(flavor = "multi_thread")]
async fn who_only_waits_or_sends_holds_no_place() {
    const SIZE: usize = 1024 * KIB;
    let media = serve(ServerConfig::new(KIB)).await;
    let clip = media.url();
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("720", 720, clip.clone())]));
    let extractors = site.registry();
    let mut s = Setup::with("queues-no-place", 1, |config| {
        config.extractors = extractors
    })
    .await;
    let q = s.core.add_queue("Q", 1).await.unwrap();

    // It waits for a choice.
    let asks = AddRequest {
        ask: Ask::Always,
        ..watch("a", q)
    };
    let asks = s.core.add(asks).await.unwrap();
    wait_for(&s.core, asks, "the question", |j| j.details.awaiting_choice).await;

    // There is no room for it.
    let huge = serve(ServerConfig::new(KIB)).await;
    huge.state.announced_len.store(1 << 50, Ordering::SeqCst);
    let full = AddRequest {
        queue: Some(q),
        ..AddRequest::new(huge.url())
    };
    let full = s.core.add(full).await.unwrap();
    expect_failure(&s.core, full, FailureKind::Disk).await;

    // Its disk is away.
    let (folder, away) = (s.dir.join("disk"), s.dir.join("away"));
    s.server.add_file("/gone.bin", SIZE, "\"1\"");
    let gate = s.server.hold("/gone.bin", 300 * KIB as u64);
    let gone = AddRequest {
        dir: Some(folder.clone()),
        queue: Some(q),
        ..AddRequest::new(s.server.url_for("/gone.bin"))
    };
    let gone = s.core.add(gone).await.unwrap();
    wait_for(&s.core, gone, "some of it", |j| j.downloaded > 0).await;
    std::fs::rename(&folder, &away).unwrap();
    // It can have noticed by itself, and failed before the pause.
    if s.core.pause(gone).await.is_ok() {
        wait_for(&s.core, gone, "the pause", is(JobState::Paused)).await;
    }
    gate.open();
    s.core.resume(gone).await.unwrap();
    let (failed, _) = wait_for_failure(&s.core, gone).await;
    assert_eq!(failed.details.facts.disk, Some(DiskProblem::Away));

    // It is complete and sends.
    let torrent = Torrent::single("Sent.bin", 100 * KIB);
    torrent.save(&s.config.download_dir);
    let sends = AddRequest {
        queue: Some(q),
        ..AddRequest::torrent(torrent.bytes())
    };
    let sends = s.core.add(sends).await.unwrap();
    let is_sending = |j: &JobView| torrents::facts(j).is_seeding();
    wait_for(&s.core, sends, "the sending", is_sending).await;

    let [a, b] = s.add_all("a", q).await;
    assert_eq!(s.is_in(q).await, (vec![a], vec![b]));
    assert!(is_sending(&job(&s.core, sends).await));
    assert!(job(&s.core, asks).await.details.awaiting_choice);
    // It goes on sending in a queue that is stopped.
    s.core.stop_queue(q).await.unwrap();
    s.complete(a).await;
    assert_eq!(s.is_in(q).await, (vec![], vec![b]));
    assert!(is_sending(&job(&s.core, sends).await));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn who_waits_for_its_time_holds_no_place() {
    let media = serve(ServerConfig::new(KIB)).await;
    let clip = media.url();
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("720", 720, clip.clone())]));
    let (s, clock) = with_times("queues-early", &site).await;
    clock.pass_to(MIDNIGHT + 15 * HOUR).await;
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let early = s.core.add(watch("a", q)).await.unwrap();
    // The user is asked at any time, also if another waits before this one.
    let asks = AddRequest {
        ask: Ask::Always,
        ..watch("b", q)
    };
    let asks = s.core.add(asks).await.unwrap();
    wait_for(&s.core, asks, "the question", |j| j.details.awaiting_choice).await;
    assert!(job(&s.core, early).await.details.scheduled);
    clock.pass_to(MIDNIGHT + 35 * HOUR).await;
    wait_for(&s.core, early, "the end", is(JobState::Completed)).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_in_a_stopped_queue_does_not_hold_up_the_end_of_everything() {
    let mut s = Setup::with("queues-all", 1, |config| config.timetable = true).await;
    let mut events = s.core.subscribe();
    let mut ends = async |core: &CoreHandle| {
        // What it says comes after what it did.
        core.list().await.unwrap();
        let (mut all, mut more) = (0, 0);
        while let Ok(event) = events.try_recv() {
            match event {
                CoreEvent::AllFinished(_) => all += 1,
                CoreEvent::MoreToDo => more += 1,
                _ => {}
            }
        }
        (all, more)
    };
    let q = s.core.add_queue("Q", 1).await.unwrap();
    let [a, b, c] = s.add_all("q", q).await;
    let m = s.add("m", MAIN).await;
    s.core.stop_queue(q).await.unwrap();
    s.complete(m).await;
    assert_eq!(ends(&s.core).await, (0, 0), "one runs there still");
    s.complete(a).await;
    assert_eq!(ends(&s.core).await, (1, 0));
    // It goes on, so there is more to do.
    s.core.start_queue(q).await.unwrap();
    assert_eq!(ends(&s.core).await, (0, 1));
    s.complete(b).await;
    // With the last that was to run out of the way, nothing has finished.
    s.core.pause(c).await.unwrap();
    wait_for(&s.core, c, "the pause", is(JobState::Paused)).await;
    let d = s.add("d", q).await;
    s.core.stop_queue(q).await.unwrap();
    s.core.resume(c).await.unwrap();
    assert_eq!(ends(&s.core).await, (0, 0));
    s.complete(d).await;
    assert_eq!(ends(&s.core).await, (1, 0));
    assert_eq!(s.is_in(q).await, (vec![], vec![c]));
    s.core.shutdown().await.unwrap();
}
