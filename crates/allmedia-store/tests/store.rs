#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use allmedia_store::{JobRecord, JobState, ProgressUpdate, Store};

fn temp_db(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("allmedia-store-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("amd.sqlite3")
}

#[tokio::test]
async fn insert_list_and_get() {
    let store = Store::in_memory().unwrap();
    let mut a = JobRecord::new("https://a.test/1", "/downloads");
    a.headers = vec![("Referer".into(), "https://a.test".into())];
    let b = JobRecord::new("https://b.test/2", "/downloads");
    store.insert_job(a.clone()).await.unwrap();
    store.insert_job(b.clone()).await.unwrap();

    let all = store.list_jobs().await.unwrap();
    assert_eq!(all, vec![a.clone(), b], "queue order is creation order");
    assert_eq!(store.get_job(a.id).await.unwrap(), Some(a));
    assert_eq!(
        store.get_job(allmedia_store::JobId::new()).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn state_destination_progress_and_delete() {
    let store = Store::in_memory().unwrap();
    let job = JobRecord::new("https://a.test/file.zip", "/dl");
    let id = job.id;
    store.insert_job(job).await.unwrap();

    store
        .set_destination(id, "file.zip".into(), "/dl/file.zip".into())
        .await
        .unwrap();
    store.set_state(id, JobState::Downloading).await.unwrap();
    store
        .save_progress(vec![(
            id,
            ProgressUpdate {
                total: Some(1000),
                downloaded: 250,
                resume: Some("{\"segments\":[]}".into()),
            },
        )])
        .await
        .unwrap();

    let got = store.get_job(id).await.unwrap().unwrap();
    assert_eq!(got.filename.as_deref(), Some("file.zip"));
    assert_eq!(got.dest, Some(PathBuf::from("/dl/file.zip")));
    assert_eq!(got.state, JobState::Downloading);
    assert_eq!((got.total, got.downloaded), (Some(1000), 250));
    assert!(got.resume.is_some());
    assert_eq!(got.completed_at, None);

    store.set_state(id, JobState::Completed).await.unwrap();
    assert!(
        store
            .get_job(id)
            .await
            .unwrap()
            .unwrap()
            .completed_at
            .is_some()
    );

    store
        .set_state(
            id,
            JobState::Failed {
                reason: "server said 404".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.get_job(id).await.unwrap().unwrap().state,
        JobState::Failed {
            reason: "server said 404".into()
        }
    );

    store.delete_job(id).await.unwrap();
    assert!(store.list_jobs().await.unwrap().is_empty());
}

#[tokio::test]
async fn settings_upsert() {
    let store = Store::in_memory().unwrap();
    assert_eq!(store.setting("speed_limit").await.unwrap(), None);
    store.set_setting("speed_limit", "1000").await.unwrap();
    store.set_setting("speed_limit", "2000").await.unwrap();
    assert_eq!(
        store.setting("speed_limit").await.unwrap().as_deref(),
        Some("2000")
    );
}

#[tokio::test]
async fn survives_reopen() {
    let path = temp_db("reopen");
    let job = JobRecord::new("https://a.test/x", "/dl");
    {
        let store = Store::open(&path).unwrap();
        store.insert_job(job.clone()).await.unwrap();
        store.set_setting("k", "v").await.unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.list_jobs().await.unwrap(), vec![job]);
    assert_eq!(store.setting("k").await.unwrap().as_deref(), Some("v"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test]
async fn concurrent_callers_are_serialized() {
    let store = Store::in_memory().unwrap();
    let tasks: Vec<_> = (0..50)
        .map(|i| {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .insert_job(JobRecord::new(format!("https://a.test/{i}"), "/dl"))
                    .await
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap().unwrap();
    }
    assert_eq!(store.list_jobs().await.unwrap().len(), 50);
}

#[tokio::test]
async fn meta_is_kept_as_it_was_given() {
    let store = Store::in_memory().unwrap();
    let mut job = JobRecord::new("https://a.test/watch", "/dl");
    job.meta = Some("{\"title\":\"A\"}".into());
    let id = job.id;
    store.insert_job(job).await.unwrap();
    let got = store.get_job(id).await.unwrap().unwrap();
    assert_eq!(got.meta.as_deref(), Some("{\"title\":\"A\"}"));

    store
        .set_meta(id, Some("{\"title\":\"B\"}".into()))
        .await
        .unwrap();
    let got = store.list_jobs().await.unwrap().remove(0);
    assert_eq!(got.meta.as_deref(), Some("{\"title\":\"B\"}"));

    store.set_meta(id, None).await.unwrap();
    assert_eq!(store.get_job(id).await.unwrap().unwrap().meta, None);
}

/// A database written before the `meta` column existed opens, keeps its
/// jobs, and gives them no meta.
#[tokio::test]
async fn a_database_from_before_meta_is_brought_up_to_date() {
    let path = temp_db("before-meta");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE jobs (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, url TEXT NOT NULL,
                headers TEXT NOT NULL DEFAULT '[]', dir TEXT NOT NULL, filename TEXT, dest TEXT,
                state TEXT NOT NULL, total INTEGER, downloaded INTEGER NOT NULL DEFAULT 0,
                resume TEXT, connections INTEGER NOT NULL, created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL, completed_at INTEGER);
             CREATE INDEX jobs_created ON jobs (created_at);
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO jobs (id, kind, url, dir, state, connections, created_at, updated_at)
             VALUES ('0193e1a0-0000-7000-8000-000000000001', '\"http\"', 'https://a.test/f',
                     '/dl', '{\"state\":\"paused\"}', 8, 1, 1);
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let jobs = store.list_jobs().await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, JobState::Paused);
    assert_eq!(jobs[0].meta, None);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
