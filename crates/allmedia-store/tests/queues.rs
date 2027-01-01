//! Which queues there are, and which job is in which: after each change, after
//! the database was closed, and in one of an older version.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use allmedia_store::{JobId, JobRecord, QueueId, QueueRecord, Store};

/// A database in an empty folder.
fn temp_db(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("store-queues-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("amd.sqlite3")
}

async fn job_in(store: &Store, queue: QueueId) -> JobId {
    let job = JobRecord {
        queue,
        ..JobRecord::new("https://a.test/file.zip", "/dl")
    };
    let id = job.id;
    store.insert_job(job).await.unwrap();
    id
}

async fn queue_of(store: &Store, job: JobId) -> QueueId {
    store.get_job(job).await.unwrap().unwrap().queue
}

#[tokio::test]
async fn queues_and_their_jobs_are_there_after_a_reopen() {
    let db = temp_db("reopen");
    let store = Store::open(&db).unwrap();
    let mut films = QueueRecord::new("Films", 1);
    let music = QueueRecord::new("Music", 10);
    store.save_queue(films.clone()).await.unwrap();
    store.save_queue(music.clone()).await.unwrap();
    let film = job_in(&store, films.id).await;
    let song = job_in(&store, films.id).await;
    let other = job_in(&store, QueueId::MAIN).await;
    store.set_queue(vec![song], music.id).await.unwrap();
    films.name = "Movies".into();
    films.at_once = 3;
    films.is_stopped = true;
    store.save_queue(films.clone()).await.unwrap();
    store.close().await;

    let store = Store::open(&db).unwrap();
    let queues = store.load_queues().await.unwrap();
    assert_eq!(queues, [films.clone(), music.clone()], "oldest first");
    assert_eq!(queue_of(&store, film).await, films.id);
    assert_eq!(queue_of(&store, song).await, music.id);
    assert_eq!(queue_of(&store, other).await, QueueId::MAIN);
}

#[tokio::test]
async fn the_jobs_of_a_deleted_queue_are_in_the_main_one() {
    let store = Store::in_memory().unwrap();
    let films = QueueRecord::new("Films", 1);
    let music = QueueRecord::new("Music", 1);
    store.save_queue(films.clone()).await.unwrap();
    store.save_queue(music.clone()).await.unwrap();
    let film = job_in(&store, films.id).await;
    let song = job_in(&store, music.id).await;
    store.delete_queue(films.id).await.unwrap();
    assert_eq!(queue_of(&store, film).await, QueueId::MAIN);
    assert_eq!(queue_of(&store, song).await, music.id);
    assert_eq!(store.load_queues().await.unwrap(), [music]);
}

/// Another program holds up the second half of each change.
#[tokio::test]
async fn a_change_that_fails_half_way_changes_nothing() {
    let db = temp_db("half");
    let store = Store::open(&db).unwrap();
    let films = QueueRecord::new("Films", 1);
    store.save_queue(films.clone()).await.unwrap();
    let first = job_in(&store, films.id).await;
    let second = job_in(&store, films.id).await;
    let other = rusqlite::Connection::open(&db).unwrap();
    let triggers = format!(
        "CREATE TRIGGER stays BEFORE DELETE ON queues
             BEGIN SELECT RAISE(ABORT, 'no'); END;
         CREATE TRIGGER sits BEFORE UPDATE OF queue ON jobs WHEN OLD.id = '{second}'
             AND NEW.queue IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'no'); END;"
    );
    other.execute_batch(&triggers).unwrap();

    store.delete_queue(films.id).await.unwrap_err();
    let elsewhere = QueueId::new_id();
    let both = vec![first, second];
    store.set_queue(both, elsewhere).await.unwrap_err();
    assert_eq!(
        store.load_queues().await.unwrap(),
        std::slice::from_ref(&films)
    );
    for job in [first, second] {
        assert_eq!(queue_of(&store, job).await, films.id);
    }
}

#[tokio::test]
async fn what_can_not_be_read_costs_neither_a_job_nor_the_other_queues() {
    let db = temp_db("unreadable");
    let store = Store::open(&db).unwrap();
    let films = QueueRecord::new("Films", 1);
    store.save_queue(films.clone()).await.unwrap();
    let job = job_in(&store, films.id).await;
    let other = rusqlite::Connection::open(&db).unwrap();
    other
        .execute_batch(
            "INSERT INTO queues VALUES ('no id', 'A', 1, 0, 0);
             INSERT INTO queues VALUES ('00000000-0000-7000-8000-000000000000', 'B', -7, 0, 0);
             INSERT INTO queues VALUES ('00000000-0000-0000-0000-000000000000', 'C', 1, 1, 0);
             UPDATE jobs SET queue = 'no id';",
        )
        .unwrap();
    assert_eq!(store.load_queues().await.unwrap(), [films]);
    assert_eq!(queue_of(&store, job).await, QueueId::MAIN);
    other
        .execute_batch("UPDATE jobs SET queue = x'00'")
        .unwrap();
    assert_eq!(queue_of(&store, job).await, QueueId::MAIN);
}

#[tokio::test]
async fn in_a_database_from_before_the_queues_every_job_is_in_the_main_one() {
    let db = temp_db("older");
    let store = Store::open(&db).unwrap();
    for _ in 0..3 {
        job_in(&store, QueueId::MAIN).await;
    }
    let before = store.list_jobs().await.unwrap();
    store.close().await;
    let other = rusqlite::Connection::open(&db).unwrap();
    other
        .execute_batch(
            "DROP TABLE queues; ALTER TABLE jobs DROP COLUMN queue; PRAGMA user_version = 2;",
        )
        .unwrap();
    drop(other);

    let store = Store::open(&db).unwrap();
    assert_eq!(store.list_jobs().await.unwrap(), before);
    assert_eq!(store.load_queues().await.unwrap(), []);
    let films = QueueRecord::new("Films", 1);
    store.save_queue(films.clone()).await.unwrap();
    store.set_queue(vec![before[0].id], films.id).await.unwrap();
    assert_eq!(queue_of(&store, before[0].id).await, films.id);
}
