#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use allmedia_store::{JobRecord, JobState, ProgressUpdate, Store, StoreError};

fn temp_db(name: &str) -> PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("store-{name}-{}", std::process::id()));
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
async fn a_completion_keeps_the_time_it_is_given() {
    let store = Store::in_memory().unwrap();
    let job = JobRecord::new("https://a.test/file.zip", "/dl");
    let id = job.id;
    store.insert_job(job).await.unwrap();
    store.set_completed(id, 1_700_000_000_123).await.unwrap();
    let got = store.get_job(id).await.unwrap().unwrap();
    assert_eq!(got.state, JobState::Completed);
    assert_eq!(got.completed_at, Some(1_700_000_000_123));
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
async fn a_setting_that_is_no_text_is_a_damaged_one() {
    let path = temp_db("setting-damage");
    let store = Store::open(&path).unwrap();
    for (key, value) in [("cut", "CAST(x'7b22ff7d' AS TEXT)"), ("bytes", "x'7b7d'")] {
        store.set_setting(key, "private").await.unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        let sql = format!("UPDATE settings SET value = {value} WHERE key = '{key}'");
        assert_eq!(conn.execute(&sql, []).unwrap(), 1);
        let read = store.setting(key).await;
        assert!(matches!(read, Err(StoreError::Corrupt(_))), "{read:?}");
        store.set_setting(key, "new").await.unwrap();
        assert_eq!(store.setting(key).await.unwrap().as_deref(), Some("new"));
    }
    drop(store);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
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

/// Three jobs in a file, the second one damaged by `sql` (`?1` is its id).
async fn with_a_damaged_job(name: &str, sql: &str) -> (PathBuf, [JobRecord; 3]) {
    let path = temp_db(name);
    let mut jobs = ["a", "b", "c"].map(|n| JobRecord::new(format!("https://{n}.test/f"), "/dl"));
    let store = Store::open(&path).unwrap();
    for (i, job) in jobs.iter_mut().enumerate() {
        job.created_at = i as i64;
        store.insert_job(job.clone()).await.unwrap();
    }
    drop(store);
    let conn = rusqlite::Connection::open(&path).unwrap();
    let changed = conn.execute(sql, [jobs[1].id.to_string()]).unwrap();
    assert_eq!(changed, 1);
    (path, jobs)
}

#[tokio::test]
async fn an_unreadable_job_is_reported_beside_the_others() {
    let (path, [a, b, c]) =
        with_a_damaged_job("broken", "UPDATE jobs SET state = '{oops' WHERE id = ?1").await;
    let store = Store::open(&path).unwrap();

    let (jobs, skipped) = store.load_jobs().await.unwrap();
    assert_eq!(jobs, [a.clone(), c.clone()]);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].id, b.id.to_string());
    assert!(skipped[0].reason.contains("state"), "{skipped:?}");

    assert_eq!(store.list_jobs().await.unwrap(), [a, c]);
    assert!(matches!(
        store.get_job(b.id).await,
        Err(StoreError::Corrupt(_))
    ));
    drop(store);

    let conn = rusqlite::Connection::open(&path).unwrap();
    let state: String = conn
        .query_row(
            "SELECT state FROM jobs WHERE id = ?1",
            [b.id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "{oops", "the row is left as it was");
    drop(conn);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

/// Every way a row can be unreadable costs that row only.
#[tokio::test]
async fn any_kind_of_damage_skips_only_that_job() {
    for (name, sql, id) in [
        (
            "kind",
            "UPDATE jobs SET kind = '\"hologram\"' WHERE id = ?1",
            None,
        ),
        (
            "headers",
            "UPDATE jobs SET headers = '\"secret\"' WHERE id = ?1",
            None,
        ),
        (
            "id",
            "UPDATE jobs SET id = 'not-an-id' WHERE id = ?1",
            Some("not-an-id"),
        ),
        (
            "null-id",
            "UPDATE jobs SET id = NULL WHERE id = ?1",
            Some(""),
        ),
        ("blob", "UPDATE jobs SET url = x'ff00' WHERE id = ?1", None),
        (
            "range",
            "UPDATE jobs SET connections = 70000 WHERE id = ?1",
            None,
        ),
    ] {
        let (path, [a, b, c]) = with_a_damaged_job(&format!("damage-{name}"), sql).await;
        let store = Store::open(&path).unwrap();
        let (jobs, skipped) = store.load_jobs().await.unwrap();
        assert_eq!(jobs, [a, c], "{name}");
        assert_eq!(skipped.len(), 1, "{name}");
        assert_eq!(skipped[0].id, id.map_or(b.id.to_string(), str::to_owned));
        assert!(!skipped[0].reason.is_empty(), "{name}");
        assert!(
            !skipped[0].reason.contains("secret"),
            "headers stay out of the reason: {skipped:?}"
        );
        drop(store);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn another_folder_takes_the_place_of_a_destination() {
    let store = Store::in_memory().unwrap();
    let job = JobRecord::new("https://a.test/file.zip", "/dl");
    let id = job.id;
    store.insert_job(job).await.unwrap();
    store.set_folder(id, "/other".into(), None).await.unwrap();
    let got = store.get_job(id).await.unwrap().unwrap();
    assert_eq!((got.dir, got.dest), (PathBuf::from("/other"), None));

    let dest = PathBuf::from("/other/file (1).zip");
    let numbered = "file (1).zip".to_owned();
    store.set_destination(id, numbered, dest).await.unwrap();
    let name = Some("file.zip".to_owned());
    let third = PathBuf::from("/third");
    store
        .set_folder(id, third.clone(), name.clone())
        .await
        .unwrap();
    let got = store.get_job(id).await.unwrap().unwrap();
    assert_eq!((got.dir, got.dest, got.filename), (third, None, name));
}

#[tokio::test]
async fn another_link_takes_the_place_of_the_old_one_with_its_headers() {
    let store = Store::in_memory().unwrap();
    let mut job = JobRecord::new("https://a.test/file?sig=1", "/dl");
    job.headers = vec![("Cookie".into(), "a=1".into())];
    let id = job.id;
    store.insert_job(job.clone()).await.unwrap();
    let link = "https://a.test/file?sig=2".to_owned();
    let headers = vec![("Cookie".to_owned(), "a=2".to_owned())];
    store
        .set_link(id, link.clone(), headers.clone())
        .await
        .unwrap();
    let got = store.get_job(id).await.unwrap().unwrap();
    (job.url, job.headers) = (link, headers);
    job.updated_at = got.updated_at;
    assert_eq!(got, job);
}
