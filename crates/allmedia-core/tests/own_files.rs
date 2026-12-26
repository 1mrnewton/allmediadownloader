//! The app deletes and writes to its own files only, and it knows them again
//! whatever has happened to them.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::PathBuf;

use allmedia_core::{AddRequest, Core, CoreConfig, CoreHandle, JobId, JobState, JobView};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::*, *};

const SIZE: usize = 300 * KIB;

struct Setup {
    dir: TestDir,
    cfg: CoreConfig,
    server: Server,
    core: CoreHandle,
}

impl Setup {
    async fn new(name: &str, size: usize) -> Self {
        let server = serve(ServerConfig::new(size)).await;
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        cfg.connections = Some(1);
        cfg.database = Some(dir.join("amd.sqlite3"));
        cfg.resume_on_start = false;
        let core = Core::spawn(cfg.clone()).await.unwrap();
        Self {
            dir,
            cfg,
            server,
            core,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join("downloads").join(name)
    }

    fn files(&self) -> Vec<String> {
        files_in(&self.dir.join("downloads"))
    }

    /// `between` is done to the database while no core has it open.
    async fn restart(&mut self, between: &[&str]) {
        self.core.shutdown().await.unwrap();
        for sql in between {
            let db = rusqlite::Connection::open(self.cfg.database.as_deref().unwrap()).unwrap();
            assert_eq!(db.execute(sql, []).unwrap(), 1, "{sql}");
        }
        self.core = Core::spawn(self.cfg.clone()).await.unwrap();
    }

    async fn add(&self, path: &str) -> JobId {
        let link = self.server.url_for(path);
        self.core.add(AddRequest::new(link)).await.unwrap()
    }

    async fn completes(&self, id: JobId) -> JobView {
        wait_for(&self.core, id, "completion", is(JobState::Completed)).await
    }
}

/// What makes of a job one that the version before has completed: it kept
/// nothing about the files.
const OF_BEFORE: &str = "UPDATE jobs SET meta = \
     NULLIF(json_remove(COALESCE(meta, '{}'), '$.file', '$.part'), '{}')";
/// The same without the size, which no version has left out.
const WITHOUT_SIZE: &str = "UPDATE jobs SET meta = NULL, total = NULL";

/// What becomes of a download between its end and its removal.
const SINCE: [&[&str]; 4] = [&[], &["a restart"], &[OF_BEFORE], &[WITHOUT_SIZE]];

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_file_goes_with_its_job_and_no_other_does() {
    let mut s = Setup::new("own-removed", SIZE).await;
    let own = s.server.body.to_vec();
    let mut longer = own.clone();
    longer.push(7);
    let mut edited = own.clone();
    edited[7] ^= 1;
    // What the user does with the file, and what is there then.
    let cases: [(&str, Option<&[u8]>); 5] = [
        ("nothing", Some(&own)),
        ("moves it and puts a longer one there", Some(&longer)),
        ("moves it and puts a copy there", Some(&own)),
        ("edits it in place", Some(&edited)),
        ("deletes it", None),
    ];
    let place = s.path("file.bin");
    for since in SINCE {
        for (what, there) in cases {
            let case = format!("{what}, {since:?}");
            let id = s.add("/file.bin").await;
            assert_eq!(s.completes(id).await.dest.as_ref(), Some(&place), "{case}");
            match (what, there) {
                ("nothing", _) => {}
                ("edits it in place", Some(edited)) => std::fs::write(&place, edited).unwrap(),
                (_, there) => {
                    std::fs::rename(&place, s.dir.join("moved.bin")).unwrap();
                    if let Some(there) = there {
                        std::fs::write(&place, there).unwrap();
                    }
                }
            }
            match since {
                [] => {}
                ["a restart"] => s.restart(&[]).await,
                sql => s.restart(sql).await,
            }

            let removed = s.core.remove(id, true).await.unwrap();

            // The version before kept the size, and that is all there is to
            // go by.
            let goes = match since {
                [OF_BEFORE] => there.is_some_and(|there| there.len() == own.len()),
                [WITHOUT_SIZE] => false,
                _ => what == "nothing",
            };
            let stays = there.filter(|_| !goes);
            assert_eq!(std::fs::read(&place).ok().as_deref(), stays, "{case}");
            assert_eq!(removed.left.as_ref(), stays.map(|_| &place), "{case}");
            assert!(s.core.list().await.unwrap().is_empty(), "{case}");
            let _ = std::fs::remove_file(&place);
            assert_eq!(s.files(), [""; 0], "{case}");
        }
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_files_every_file_stays_and_none_is_told_of() {
    let s = Setup::new("own-kept", SIZE).await;
    let id = s.add("/file.bin").await;
    s.completes(id).await;
    std::fs::write(s.path("file.bin"), "mine").unwrap();
    let removed = s.core.remove(id, false).await.unwrap();
    assert_eq!(removed.left, None);
    assert_eq!(std::fs::read(s.path("file.bin")).unwrap(), b"mine");
    s.core.shutdown().await.unwrap();
}

/// A folder in the place of the file, or a link to a file elsewhere.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn what_is_no_file_at_all_stays_too() {
    let s = Setup::new("own-no-file", SIZE).await;
    let place = s.path("file.bin");
    let elsewhere = s.dir.join("elsewhere.bin");
    for is_link in [false, true] {
        let id = s.add("/file.bin").await;
        s.completes(id).await;
        std::fs::rename(&place, &elsewhere).unwrap();
        if is_link {
            std::os::unix::fs::symlink(&elsewhere, &place).unwrap();
        } else {
            std::fs::create_dir(&place).unwrap();
        }
        let removed = s.core.remove(id, true).await.unwrap();
        assert_eq!(removed.left.as_ref(), Some(&place));
        assert_eq!(s.files(), ["file.bin"]);
        assert!(std::fs::read(&elsewhere).unwrap() == *s.server.body);
        let _ = std::fs::remove_dir(&place);
    }
    s.core.shutdown().await.unwrap();
}
