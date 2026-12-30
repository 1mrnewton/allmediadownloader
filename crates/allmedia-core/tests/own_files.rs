//! The app deletes and writes to its own files only, and it knows them again
//! whatever has happened to them.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::PathBuf, sync::atomic::Ordering};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreHandle, FailureKind, JobId, JobState, JobView,
};
use allmedia_engine::slow_disk::{self, Slow};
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

const LONG: usize = 9_000_000;

/// What can happen to the partial file of a download that is paused.
#[tokio::test(flavor = "multi_thread")]
async fn a_partial_file_of_another_length_is_written_anew_under_its_name() {
    for len in [0, 5_000_000, LONG as u64 + 1] {
        for since in ["nothing", "a restart", "a failure", "a removal"] {
            let case = format!("{len} bytes, {since}");
            let mut s = Setup::new("own-cut", LONG).await;
            let body = s.server.add_file("/sh1.bin", LONG, "\"sh1\"");
            hold_back(&s.server);
            let id = s.add("/sh1.bin").await;
            wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
            s.core.pause(id).await.unwrap();
            wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
            let_through(&s.server);
            let part = std::fs::File::options()
                .write(true)
                .open(s.path("sh1.bin.amdpart"))
                .unwrap();
            part.set_len(len).unwrap();
            drop(part);

            match since {
                "a restart" => s.restart(&[]).await,
                // A try that gets nowhere near the file.
                "a failure" => {
                    s.server.expire("/sh1.bin");
                    s.core.resume(id).await.unwrap();
                    let (failed, _) = wait_for_failure(&s.core, id).await;
                    assert_eq!(failed.downloaded, 0, "{case}");
                    assert_eq!(s.files(), [""; 0], "{case}");
                    s.server.add_file("/sh1.bin", LONG, "\"sh1\"");
                }
                "a removal" => {
                    s.core.remove(id, false).await.unwrap();
                    assert_eq!(s.files(), [""; 0], "{case}");
                    s.core.shutdown().await.unwrap();
                    continue;
                }
                _ => {}
            }
            s.core.resume(id).await.unwrap();
            assert_eq!(s.completes(id).await.name, "sh1.bin", "{case}");
            assert!(std::fs::read(s.path("sh1.bin")).unwrap() == *body, "{case}");
            assert_eq!(s.files(), ["sh1.bin"], "{case}");
            s.core.shutdown().await.unwrap();
        }
    }
}

/// Partial files have the full length from the start, so two downloads of
/// one length have files that only differ in what is in them.
#[tokio::test(flavor = "multi_thread")]
async fn partial_files_that_changed_places_make_no_mixed_file() {
    let s = Setup::new("own-swapped", LONG).await;
    let mut downloads = Vec::new();
    hold_back(&s.server);
    for name in ["one.bin", "two.bin"] {
        let content = match name {
            "one.bin" => s.server.body.to_vec(),
            _ => s.server.body.iter().rev().copied().collect(),
        };
        let path = format!("/{name}");
        let body = s.server.add_body(&path, content, &format!("\"{name}\""));
        let id = s.add(&path).await;
        wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
        s.core.pause(id).await.unwrap();
        wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
        downloads.push((id, name, body));
    }
    let_through(&s.server);
    let [one, two, between] =
        ["one.bin.amdpart", "two.bin.amdpart", "between"].map(|name| s.path(name));
    std::fs::rename(&one, &between).unwrap();
    std::fs::rename(&two, &one).unwrap();
    std::fs::rename(&between, &two).unwrap();
    let foreign = [&one, &two].map(|part| std::fs::read(part).unwrap());

    for (id, name, body) in &downloads {
        s.core.resume(*id).await.unwrap();
        let dest = s.completes(*id).await.dest.unwrap();
        assert!(std::fs::read(dest).unwrap() == **body, "{name}");
    }
    let names = [
        "one (1).bin",
        "one.bin.amdpart",
        "two (1).bin",
        "two.bin.amdpart",
    ];
    assert_eq!(s.files(), names);
    for (part, was) in [&one, &two].into_iter().zip(foreign) {
        assert!(std::fs::read(part).unwrap() == was, "{part:?}");
    }
    s.core.shutdown().await.unwrap();
}

/// It is still the job's, but not what the job has written.
#[tokio::test(flavor = "multi_thread")]
async fn a_partial_file_that_was_edited_is_written_anew_under_its_name() {
    let s = Setup::new("own-edited", LONG).await;
    hold_back(&s.server);
    let id = s.add("/file.bin").await;
    wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
    s.core.pause(id).await.unwrap();
    let paused = wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    let_through(&s.server);
    let part = s.path("file.bin.amdpart");
    let mut edited = std::fs::read(&part).unwrap();
    edited[paused.downloaded as usize - 1] ^= 1;
    std::fs::write(&part, edited).unwrap();

    s.core.resume(id).await.unwrap();
    assert_eq!(s.completes(id).await.name, "file.bin");
    assert!(std::fs::read(s.path("file.bin")).unwrap() == *s.server.body);
    assert_eq!(s.files(), ["file.bin"]);
    s.core.shutdown().await.unwrap();
}

/// The app and the command line have a database each and can have one folder.
/// Two partial files of one link are alike in name and length.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_leaves_the_partial_file_of_another_download_of_the_link() {
    for delete_files in [false, true] {
        let s = Setup::new("own-twice", LONG).await;
        let body = s.server.add_file("/sh1.bin", LONG, "\"sh1\"");
        hold_back(&s.server);
        let first = s.add("/sh1.bin").await;
        wait_for(&s.core, first, "some of it", |j| j.downloaded > 0).await;
        s.core.pause(first).await.unwrap();
        wait_for(&s.core, first, "pause", is(JobState::Paused)).await;
        std::fs::remove_file(s.path("sh1.bin.amdpart")).unwrap();

        let mut cfg = s.cfg.clone();
        cfg.database = Some(s.dir.join("other.sqlite3"));
        let other = Core::spawn(cfg).await.unwrap();
        let link = s.server.url_for("/sh1.bin");
        let second = other.add(AddRequest::new(link)).await.unwrap();
        wait_for(&other, second, "some of it", |j| j.downloaded > 0).await;
        assert_eq!(s.files(), ["sh1.bin.amdpart"]);

        s.core.remove(first, delete_files).await.unwrap();
        assert_eq!(s.files(), ["sh1.bin.amdpart"]);
        let_through(&s.server);
        wait_for(&other, second, "completion", is(JobState::Completed)).await;
        assert!(std::fs::read(s.path("sh1.bin")).unwrap() == *body);
        assert_eq!(s.files(), ["sh1.bin"]);
        other.shutdown().await.unwrap();
        s.core.shutdown().await.unwrap();
    }
}

const MIB: u64 = 1024 * KIB as u64;

/// Two programs with one folder: this one has begun with a link and lost its
/// partial file, and the other downloads the same link by now, under the same
/// name. The other one has more of it, and so all that this one had.
struct Two {
    s: Setup,
    body: std::sync::Arc<Vec<u8>>,
    first: JobId,
    other: CoreHandle,
    second: JobId,
    gate: allmedia_testkit::Gate,
}

impl Two {
    async fn new(name: &str) -> Self {
        let s = Setup::new(name, LONG).await;
        let body = s.server.add_file("/sh1.bin", LONG, "\"sh1\"");
        let part = s.path("sh1.bin.amdpart");
        let gate = s.server.hold("/sh1.bin", MIB);
        let first = s.add("/sh1.bin").await;
        gate.holds(1).await;
        wait_for(&s.core, first, "some of it", |j| j.downloaded == MIB).await;
        s.core.pause(first).await.unwrap();
        wait_for(&s.core, first, "pause", is(JobState::Paused)).await;
        std::fs::remove_file(&part).unwrap();

        let next = s.server.hold("/sh1.bin", 3 * MIB);
        gate.open();
        let mut cfg = s.cfg.clone();
        cfg.database = Some(s.dir.join("other.sqlite3"));
        let other = Core::spawn(cfg).await.unwrap();
        let link = s.server.url_for("/sh1.bin");
        let second = other.add(AddRequest::new(link)).await.unwrap();
        wait_for(&other, second, "more of it", |j| j.downloaded == 3 * MIB).await;
        assert_eq!(s.files(), ["sh1.bin.amdpart"]);
        Self {
            s,
            body,
            first,
            other,
            second,
            gate: next,
        }
    }

    async fn pause_other(&self) {
        self.other.pause(self.second).await.unwrap();
        wait_for(&self.other, self.second, "pause", is(JobState::Paused)).await;
    }

    async fn pause_first(&self) {
        self.s.core.pause(self.first).await.unwrap();
        wait_for(&self.s.core, self.first, "pause", is(JobState::Paused)).await;
    }

    /// The other one ends with a file of its own that is right.
    async fn other_ends_right(&self) -> PathBuf {
        let done = wait_for(
            &self.other,
            self.second,
            "completion",
            is(JobState::Completed),
        )
        .await;
        let dest = done.dest.unwrap();
        assert!(std::fs::read(&dest).unwrap() == *self.body);
        dest
    }

    async fn first_ends_right(&self) -> PathBuf {
        let dest = self.s.completes(self.first).await.dest.unwrap();
        assert!(std::fs::read(&dest).unwrap() == *self.body);
        dest
    }

    async fn shutdown(self) {
        self.other.shutdown().await.unwrap();
        self.s.core.shutdown().await.unwrap();
    }
}

/// The other program loads the file in three places at once, and has less of
/// the first than this one had. What this one knows its file by is there all the
/// same, so it must not go on with that one, and leave out what is missing. Nor
/// may it if the whole folder was deleted, and the other one has made it again.
#[tokio::test(flavor = "multi_thread")]
async fn what_another_program_lacks_is_never_missing_from_a_finished_file() {
    const LEN: usize = 32 * MIB as usize;
    const FIRST: u64 = 11 * MIB;
    // The second range begins a little before `FIRST`, and between the two is
    // nothing.
    const EACH: u64 = 10_816 * KIB as u64;
    for is_folder_lost in [true, false] {
        for is_first_first in [true, false] {
            let case = format!("folder: {is_folder_lost}, this one first: {is_first_first}");
            let s = Setup::new("two-holes", KIB).await;
            let body = s.server.add_file("/big.bin", LEN, "\"big\"");
            let part = s.path("big.bin.amdpart");
            let gate = s.server.hold("/big.bin", FIRST);
            let first = s.add("/big.bin").await;
            wait_for(&s.core, first, "some of it", |j| j.downloaded == FIRST).await;
            s.core.pause(first).await.unwrap();
            wait_for(&s.core, first, "pause", is(JobState::Paused)).await;
            if is_folder_lost {
                std::fs::remove_dir_all(s.dir.join("downloads")).unwrap();
            } else {
                std::fs::remove_file(&part).unwrap();
            }

            let next = s.server.hold("/big.bin", EACH);
            gate.open();
            let mut cfg = s.cfg.clone();
            cfg.database = Some(s.dir.join("other.sqlite3"));
            cfg.connections = Some(3);
            let other = Core::spawn(cfg).await.unwrap();
            let link = s.server.url_for("/big.bin");
            let second = other.add(AddRequest::new(link)).await.unwrap();
            wait_for(&other, second, "its share", |j| j.downloaded == 3 * EACH).await;
            other.pause(second).await.unwrap();
            wait_for(&other, second, "pause", is(JobState::Paused)).await;
            next.open();

            let mut both = [(&s.core, first, "big (1).bin"), (&other, second, "big.bin")];
            if !is_first_first {
                both.reverse();
            }
            for (core, id, name) in both {
                core.resume(id).await.unwrap();
                let done = wait_for(core, id, "completion", is(JobState::Completed)).await;
                let made = std::fs::read(done.dest.unwrap()).unwrap();
                let wrong = made.iter().zip(body.iter()).filter(|(a, b)| a != b);
                assert_eq!((made.len(), wrong.count()), (LEN, 0), "{case}: {name}");
                assert_eq!(done.name, name, "{case}");
            }
            assert_eq!(s.files(), ["big (1).bin", "big.bin"], "{case}");
            other.shutdown().await.unwrap();
            s.core.shutdown().await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_writes_to_the_partial_file_that_another_program_writes_to() {
    for end in ["is removed", "completes first", "completes last"] {
        let two = Two::new("two-running").await;
        let (s, first) = (&two.s, two.first);
        s.core.resume(first).await.unwrap();
        let has_some = |j: &JobView| j.name == "sh1 (1).bin" && j.downloaded > 0;
        wait_for(&s.core, first, "a name of its own", has_some).await;
        assert_eq!(s.files(), ["sh1 (1).bin.amdpart", "sh1.bin.amdpart"]);
        match end {
            "is removed" => {
                two.pause_first().await;
                s.core.remove(first, true).await.unwrap();
                assert_eq!(s.files(), ["sh1.bin.amdpart"]);
                two.gate.open();
                two.other_ends_right().await;
                assert_eq!(s.files(), ["sh1.bin"]);
            }
            "completes first" => {
                two.pause_other().await;
                two.gate.open();
                two.first_ends_right().await;
                two.other.resume(two.second).await.unwrap();
                two.other_ends_right().await;
                assert_eq!(s.files(), ["sh1 (1).bin", "sh1.bin"]);
            }
            _ => {
                two.pause_first().await;
                two.gate.open();
                two.other_ends_right().await;
                s.core.resume(first).await.unwrap();
                two.first_ends_right().await;
                assert_eq!(s.files(), ["sh1 (1).bin", "sh1.bin"]);
            }
        }
        two.shutdown().await;
    }
}

/// It has all that the first one had, but nobody can be sure of that. So that
/// one begins anew under a name of its own, whatever else has happened.
#[tokio::test(flavor = "multi_thread")]
async fn the_partial_file_of_another_program_is_left_alone() {
    for end in [
        "is removed",
        "a restart",
        "completes",
        "has changed",
        "comes without ranges",
        "the other is removed",
    ] {
        let mut two = Two::new("two-paused").await;
        two.pause_other().await;
        let part = two.s.path("sh1.bin.amdpart");
        let was = std::fs::read(&part).unwrap();
        let is_as_it_was = || std::fs::read(&part).unwrap() == was;
        match end {
            "has changed" => two.body = two.s.server.add_file("/sh1.bin", LONG, "\"new\""),
            "comes without ranges" => two.s.server.state.ranges.store(false, Ordering::SeqCst),
            _ => {}
        }
        two.s.core.resume(two.first).await.unwrap();
        // Without ranges the list says nothing of what there is.
        let own = two.s.path("sh1 (1).bin.amdpart");
        let begins = || std::fs::metadata(&own).is_ok_and(|found| found.len() > 0);
        wait_until("it writes to a file of its own", begins).await;
        assert!(is_as_it_was(), "{end}");

        let mut left = vec!["sh1 (1).bin", "sh1.bin"];
        match end {
            "is removed" | "a restart" => {
                two.pause_first().await;
                if end == "a restart" {
                    two.s.restart(&[]).await;
                }
                two.s.core.remove(two.first, true).await.unwrap();
                assert_eq!(two.s.files(), ["sh1.bin.amdpart"], "{end}");
                assert!(is_as_it_was(), "{end}");
                two.gate.open();
                left = vec!["sh1.bin"];
            }
            "the other is removed" => {
                two.other.remove(two.second, true).await.unwrap();
                assert_eq!(two.s.files(), ["sh1 (1).bin.amdpart"]);
                two.gate.open();
                two.first_ends_right().await;
                assert_eq!(two.s.files(), ["sh1 (1).bin"]);
                two.shutdown().await;
                continue;
            }
            _ => {
                two.gate.open();
                two.first_ends_right().await;
                assert!(is_as_it_was(), "{end}");
                two.s.server.state.ranges.store(true, Ordering::SeqCst);
            }
        }
        two.other.resume(two.second).await.unwrap();
        assert_eq!(two.other_ends_right().await, two.s.path("sh1.bin"));
        assert_eq!(two.s.files(), left, "{end}");
        two.shutdown().await;
    }
}

/// Two programs that have the same list, as when the app was copied with its
/// data: each takes the partial file for its own.
#[tokio::test(flavor = "multi_thread")]
async fn one_of_two_that_know_the_same_partial_file_gives_it_up() {
    for is_removed in [false, true] {
        let mut s = Setup::new("two-alike", LONG).await;
        let gate = s.server.hold("/file.bin", MIB);
        let id = s.add("/file.bin").await;
        wait_for(&s.core, id, "some of it", |j| j.downloaded == MIB).await;
        s.core.pause(id).await.unwrap();
        wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
        let next = s.server.hold("/file.bin", MIB);
        gate.open();
        s.core.shutdown().await.unwrap();
        let mut cfg = s.cfg.clone();
        cfg.database = Some(s.dir.join("other.sqlite3"));
        std::fs::copy(s.dir.join("amd.sqlite3"), s.dir.join("other.sqlite3")).unwrap();
        s.core = Core::spawn(s.cfg.clone()).await.unwrap();
        let other = Core::spawn(cfg).await.unwrap();

        s.core.resume(id).await.unwrap();
        let goes_on = |j: &JobView| j.state == JobState::Downloading && j.downloaded > MIB;
        wait_for(&s.core, id, "more of it", goes_on).await;
        assert_eq!(s.files(), ["file.bin.amdpart"]);
        // The other one waits a little, and then begins anew.
        other.resume(id).await.unwrap();
        let begins = |j: &JobView| j.name == "file (1).bin" && j.downloaded > 0;
        wait_for(&other, id, "another name", begins).await;

        let mut left = vec!["file (1).bin", "file.bin"];
        if is_removed {
            // It has given the file up, whoever is at work on it now.
            s.core.pause(id).await.unwrap();
            wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
            other.remove(id, true).await.unwrap();
            let is_alone = || s.files() == ["file.bin.amdpart"];
            wait_until("only the first one's file is left", is_alone).await;
            s.core.resume(id).await.unwrap();
            left.remove(0);
        }
        next.open();
        s.completes(id).await;
        if !is_removed {
            wait_for(&other, id, "completion", is(JobState::Completed)).await;
        }
        for name in &left {
            assert!(
                std::fs::read(s.path(name)).unwrap() == *s.server.body,
                "{name}"
            );
        }
        assert_eq!(s.files(), left);
        other.shutdown().await.unwrap();
        s.core.shutdown().await.unwrap();
    }
}

/// Its folder is out of reach, and another program loads the same link into the
/// one that is there instead. That is no reason to give up what is in its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_is_away_is_waited_for_beside_the_file_of_another_program() {
    let s = Setup::new("two-away", LONG).await;
    let body = s.server.add_file("/sh1.bin", LONG, "\"sh1\"");
    let gate = s.server.hold("/sh1.bin", MIB);
    let first = s.add("/sh1.bin").await;
    wait_for(&s.core, first, "some of it", |j| j.downloaded == MIB).await;
    s.core.pause(first).await.unwrap();
    wait_for(&s.core, first, "pause", is(JobState::Paused)).await;
    let (downloads, away) = (s.dir.join("downloads"), s.dir.join("away"));
    std::fs::rename(&downloads, &away).unwrap();
    s.server.expire("/sh1.bin");
    s.core.resume(first).await.unwrap();
    wait_for_failure(&s.core, first).await;
    assert_eq!(job(&s.core, first).await.details.out_of_reach, Some(MIB));
    s.server.add_file("/sh1.bin", LONG, "\"sh1\"");

    let next = s.server.hold("/sh1.bin", 3 * MIB);
    gate.open();
    let mut cfg = s.cfg.clone();
    cfg.database = Some(s.dir.join("other.sqlite3"));
    let other = Core::spawn(cfg).await.unwrap();
    let link = s.server.url_for("/sh1.bin");
    let second = other.add(AddRequest::new(link)).await.unwrap();
    wait_for(&other, second, "more of it", |j| j.downloaded == 3 * MIB).await;
    other.pause(second).await.unwrap();
    wait_for(&other, second, "pause", is(JobState::Paused)).await;
    for _ in 0..2 {
        s.core.resume(first).await.unwrap();
        expect_failure(&s.core, first, FailureKind::Disk).await;
        let failed = job(&s.core, first).await;
        assert_eq!(failed.downloaded, 0);
        assert_eq!(failed.details.out_of_reach, Some(MIB));
        assert_eq!(s.files(), ["sh1.bin.amdpart"]);
    }
    next.open();
    other.resume(second).await.unwrap();
    wait_for(&other, second, "completion", is(JobState::Completed)).await;
    assert!(std::fs::read(s.path("sh1.bin")).unwrap() == *body);
    other.shutdown().await.unwrap();

    std::fs::remove_dir_all(&downloads).unwrap();
    std::fs::rename(&away, &downloads).unwrap();
    let before = s.server.state.range_log.lock().unwrap().len();
    s.core.resume(first).await.unwrap();
    s.completes(first).await;
    assert!(std::fs::read(s.path("sh1.bin")).unwrap() == *body);
    let asked = ranges_since(&s.server, before);
    assert!(
        asked.iter().all(|range| range_start(range) > 0),
        "{asked:?}"
    );
    assert_eq!(s.files(), ["sh1.bin"]);
    s.core.shutdown().await.unwrap();
}

/// A folder that comes from a backup, or was moved to another disk. A copy that
/// has not kept the time can't be told from the file of another program.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_of_the_partial_file_is_gone_on_with_if_it_has_kept_the_time() {
    for (has_time, is_removed) in [(true, false), (true, true), (false, false)] {
        let mut s = Setup::new("own-copied", LONG).await;
        let gate = s.server.hold("/file.bin", MIB);
        let id = s.add("/file.bin").await;
        wait_for(&s.core, id, "some of it", |j| j.downloaded == MIB).await;
        s.core.pause(id).await.unwrap();
        wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
        gate.open();
        s.core.shutdown().await.unwrap();
        let (downloads, old) = (s.dir.join("downloads"), s.dir.join("old"));
        std::fs::rename(&downloads, &old).unwrap();
        std::fs::create_dir(&downloads).unwrap();
        let (from, to) = (old.join("file.bin.amdpart"), s.path("file.bin.amdpart"));
        // `std::fs::copy` can keep the day it was made, as few others do.
        std::fs::write(&to, std::fs::read(&from).unwrap()).unwrap();
        if has_time {
            let time = std::fs::metadata(&from).unwrap().modified().unwrap();
            let copy = std::fs::File::options().write(true).open(&to).unwrap();
            copy.set_modified(time).unwrap();
        }
        s.core = Core::spawn(s.cfg.clone()).await.unwrap();

        let next = s.server.hold("/file.bin", MIB);
        let before = s.server.state.range_log.lock().unwrap().len();
        s.core.resume(id).await.unwrap();
        // Not by the gate: what is left of the first transfer can come to it.
        wait_for(&s.core, id, "its beginning", is(JobState::Downloading)).await;
        if is_removed {
            // From here on it is the job's own.
            s.core.pause(id).await.unwrap();
            wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
            s.core.remove(id, true).await.unwrap();
            assert_eq!(s.files(), [""; 0]);
            s.core.shutdown().await.unwrap();
            continue;
        }
        next.open();
        let done = s.completes(id).await;
        assert!(std::fs::read(done.dest.unwrap()).unwrap() == *s.server.body);
        let asked = ranges_since(&s.server, before);
        let begins_anew = asked.iter().any(|range| range_start(range) == 0);
        assert_eq!(begins_anew, !has_time, "{asked:?}");
        let left: &[&str] = match has_time {
            true => &["file.bin"],
            false => &["file (1).bin", "file.bin.amdpart"],
        };
        assert_eq!(s.files(), left);
        s.core.shutdown().await.unwrap();
    }
}

/// A download of parts only wants its partial file to keep the name, and so it
/// empties one of its own.
#[tokio::test(flavor = "multi_thread")]
async fn parts_leave_the_partial_file_of_another_program_as_it_is() {
    let mut s = Setup::new("two-forms", SIZE).await;
    let site = Site::new(|_| unreachable!());
    s.cfg.extractors = site.registry();
    s.restart(&[]).await;
    let video = padded(fixture("av.mp4"), LONG);
    s.server.add_body("/v.mp4", video, "\"v\"");
    let stream = serve_stream(&s.server, "/hls/", "");
    let file = mp4("same", 720, s.server.url_for("/v.mp4"));
    site.set(move |url| page(url, "Sunset", vec![file.clone()]));
    hold_back(&s.server);
    let id = s.add("/watch/1").await;
    wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    let_through(&s.server);

    // The same bytes in another file.
    let part = s.path("Sunset.mp4.amdpart");
    let theirs = std::fs::read(&part).unwrap();
    std::fs::remove_file(&part).unwrap();
    std::fs::write(&part, &theirs).unwrap();
    let stream = hls("same", 720, stream);
    site.set(move |url| page(url, "Sunset", vec![stream.clone()]));
    s.core.resume(id).await.unwrap();
    assert_eq!(s.completes(id).await.name, "Sunset (1).mp4");
    assert!(std::fs::read(&part).unwrap() == theirs);
    assert_eq!(s.files(), ["Sunset (1).mp4", "Sunset.mp4.amdpart"]);
    s.core.shutdown().await.unwrap();
}

/// A disk that sleeps, or is far away, takes its time to say what is in a
/// file. Only the download that has to know waits for that.
#[tokio::test(flavor = "multi_thread")]
async fn a_disk_that_reads_slowly_holds_up_no_other_download() {
    let s = Setup::new("own-slow-reads", LONG).await;
    hold_back(&s.server);
    let mut begun = Vec::new();
    for name in ["/fails.bin", "/waits.bin"] {
        s.server.add_file(name, LONG, "\"it\"");
        let id = s.add(name).await;
        wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
        s.core.pause(id).await.unwrap();
        begun.push(wait_for(&s.core, id, "pause", is(JobState::Paused)).await);
    }
    let_through(&s.server);
    let [fails, waits] = begun.try_into().unwrap();

    let disk = slow_disk::hold(Slow::Read, s.dir.join("downloads"));
    s.server.expire("/fails.bin");
    s.core.resume(fails.id).await.unwrap();
    let (failed, _) = wait_for_failure(&s.core, fails.id).await;
    assert_eq!(failed.downloaded, fails.downloaded);
    s.core.resume(waits.id).await.unwrap();
    disk.is_asked(1).await;

    // Another one starts, stops and ends meanwhile, and the list is told.
    let gate = s.server.hold("/file.bin", MIB);
    let other = s.add("/file.bin").await;
    wait_for(&s.core, other, "some of it", |j| j.downloaded > 0).await;
    s.core.pause(other).await.unwrap();
    wait_for(&s.core, other, "pause", is(JobState::Paused)).await;
    assert_eq!(s.core.list().await.unwrap().len(), 3);
    assert_eq!(job(&s.core, waits.id).await.state, JobState::Probing);
    s.core.pause(waits.id).await.unwrap();
    let paused = wait_for(&s.core, waits.id, "pause", is(JobState::Paused)).await;
    assert_eq!(paused.downloaded, waits.downloaded);

    drop(disk);
    gate.open();
    s.server.add_file("/fails.bin", LONG, "\"it\"");
    for id in [fails.id, waits.id, other] {
        s.core.resume(id).await.unwrap();
        s.completes(id).await;
    }
    assert_eq!(s.files(), ["fails.bin", "file.bin", "waits.bin"]);
    s.core.shutdown().await.unwrap();
}

/// The app chooses the folder by what the file is, and only when it is about
/// to be made.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_in_the_folder_of_its_category_is_known_too() {
    for len in [0, 5_000_000, LONG as u64] {
        let mut s = Setup::new("own-category", LONG).await;
        s.cfg.timetable = true;
        s.restart(&[]).await;
        let body = s.server.add_file("/clip.mp4", LONG, "\"clip\"");
        let place = s.path("Video/clip.mp4");
        let in_folder = || files_in(place.parent().unwrap());
        for is_changed in [false, true] {
            let case = format!("{len} bytes, changed: {is_changed}");
            hold_back(&s.server);
            let id = s.add("/clip.mp4").await;
            wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
            s.core.pause(id).await.unwrap();
            wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
            let_through(&s.server);
            assert_eq!(in_folder(), ["clip.mp4.amdpart"], "{case}");
            let part = s.path("Video/clip.mp4.amdpart");
            let part = std::fs::File::options().write(true).open(part).unwrap();
            part.set_len(len).unwrap();
            drop(part);
            s.restart(&[]).await;

            s.core.resume(id).await.unwrap();
            assert_eq!(s.completes(id).await.dest.as_ref(), Some(&place), "{case}");
            assert!(std::fs::read(&place).unwrap() == *body, "{case}");
            assert_eq!(in_folder(), ["clip.mp4"], "{case}");
            s.restart(&[]).await;

            if is_changed {
                std::fs::rename(&place, s.dir.join("moved.mp4")).unwrap();
                std::fs::write(&place, "mine").unwrap();
            }
            let removed = s.core.remove(id, true).await.unwrap();
            assert_eq!(removed.left.is_some(), is_changed, "{case}");
            let left = std::fs::read(&place).ok();
            let mine = is_changed.then_some(&b"mine"[..]);
            assert_eq!(left.as_deref(), mine, "{case}");
        }
        s.core.shutdown().await.unwrap();
    }
}

/// Every file and folder in the download folder.
fn all_in(folder: &std::path::Path) -> Vec<String> {
    let mut all = Vec::new();
    let mut open = vec![folder.to_owned()];
    while let Some(next) = open.pop() {
        for entry in std::fs::read_dir(next).into_iter().flatten().flatten() {
            all.push(
                entry
                    .path()
                    .strip_prefix(folder)
                    .unwrap()
                    .display()
                    .to_string(),
            );
            open.push(entry.path());
        }
    }
    all.sort();
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_of_a_category_goes_with_the_download_it_was_made_for() {
    let mut s = Setup::new("own-folder", LONG).await;
    s.cfg.timetable = true;
    s.restart(&[]).await;
    let downloads = s.dir.join("downloads");
    let video = s.path("Video");
    for name in ["/a.mp4", "/b.mp4"] {
        s.server.add_file(name, LONG, "\"it\"");
    }

    // Removed in the middle, or complete, and then after a restart too.
    for (is_complete, restarts) in [(false, false), (true, false), (true, true)] {
        hold_back(&s.server);
        let id = s.add("/a.mp4").await;
        wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
        assert!(video.is_dir());
        if is_complete {
            let_through(&s.server);
            s.completes(id).await;
        }
        if restarts {
            s.restart(&[]).await;
        }
        s.core.remove(id, true).await.unwrap();
        wait_until("nothing is left", || all_in(&downloads).is_empty()).await;
        assert!(downloads.is_dir());
        let_through(&s.server);
    }

    // The one it was made for goes first, and then the last one in it.
    let first = s.add("/a.mp4").await;
    s.completes(first).await;
    let second = s.add("/b.mp4").await;
    s.completes(second).await;
    s.core.remove(first, true).await.unwrap();
    assert_eq!(all_in(&downloads), ["Video", "Video/b.mp4"]);
    s.core.remove(second, true).await.unwrap();
    assert_eq!(all_in(&downloads), [""; 0]);

    // Something else is in it, or it is another one by now.
    for is_another in [false, true] {
        let id = s.add("/a.mp4").await;
        s.completes(id).await;
        if is_another {
            std::fs::remove_dir_all(&video).unwrap();
            std::fs::create_dir(&video).unwrap();
        } else {
            std::fs::write(video.join("mine.txt"), "mine").unwrap();
        }
        s.core.remove(id, true).await.unwrap();
        let left: &[&str] = match is_another {
            true => &["Video"],
            false => &["Video", "Video/mine.txt"],
        };
        assert_eq!(all_in(&downloads), left);
        std::fs::remove_dir_all(&video).unwrap();
    }
    // It was there before.
    std::fs::create_dir(&video).unwrap();
    let id = s.add("/a.mp4").await;
    s.completes(id).await;
    s.core.remove(id, true).await.unwrap();
    assert_eq!(all_in(&downloads), ["Video"]);
    s.core.shutdown().await.unwrap();
}

/// Wherever it is stopped: while it is asked what the stream has, or for its
/// first piece, or in one of the moments between.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_stops_before_its_first_piece_leaves_nothing() {
    let mut s = Setup::new("own-no-piece", SIZE).await;
    let site = Site::new(|_| unreachable!());
    s.cfg.extractors = site.registry();
    s.cfg.timetable = true;
    s.restart(&[]).await;
    let stream = hls("one", 720, serve_stream(&s.server, "/hls/", ""));
    site.set(move |url| page(url, "Sunset", vec![stream.clone()]));
    let downloads = s.dir.join("downloads");
    let gates = ["/hls/init.mp4", "/hls/seg0.m4s"].map(|path| s.server.hold(path, 0));

    let begun = |j: &JobView| j.dest.is_some() && j.state == JobState::Downloading;
    for steps in 0..60 {
        let id = s.add("/watch/1").await;
        wait_for(&s.core, id, "its beginning", begun).await;
        for _ in 0..steps {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        s.core.pause(id).await.unwrap();
        let paused = wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
        assert_eq!(paused.downloaded, 0);
        assert_eq!(all_in(&downloads), [""; 0], "{steps}");
        s.core.remove(id, false).await.unwrap();
    }

    // It is made again for the next try.
    let id = s.add("/watch/1").await;
    wait_for(&s.core, id, "its beginning", begun).await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    assert_eq!(all_in(&downloads), [""; 0]);
    gates.iter().for_each(|gate| gate.open());
    s.core.resume(id).await.unwrap();
    s.completes(id).await;
    assert_eq!(all_in(&downloads), ["Video", "Video/Sunset.mp4"]);
    s.core.shutdown().await.unwrap();
}

/// The same format id is one file today and a stream tomorrow, or the other
/// way round.
#[tokio::test(flavor = "multi_thread")]
async fn a_format_that_changes_its_form_leaves_nothing_of_the_old_one() {
    for is_file_first in [true, false] {
        for end in [
            "goes on",
            "is removed half-way",
            "fails first",
            "is removed",
        ] {
            let case = format!("a file first: {is_file_first}, {end}");
            let mut s = Setup::new("own-form", SIZE).await;
            let site = Site::new(|_| unreachable!());
            s.cfg.extractors = site.registry();
            s.restart(&[]).await;
            let video = padded(fixture("av.mp4"), LONG);
            s.server.add_body("/v.mp4", video.clone(), "\"v\"");
            let stream = serve_stream(&s.server, "/hls/", "");
            let file = mp4("same", 720, s.server.url_for("/v.mp4"));
            let stream = hls("same", 720, stream);
            let offer = |is_file: bool| {
                let format = if is_file { &file } else { &stream }.clone();
                site.set(move |url| page(url, "Sunset", vec![format.clone()]));
            };
            let has_some = |j: &JobView| j.state == JobState::Downloading && j.downloaded > 0;

            offer(is_file_first);
            // Each of the two stops in the middle.
            hold_back(&s.server);
            let gate = s.server.hold("/hls/seg1.m4s", 0);
            let id = s.add("/watch/1").await;
            wait_for(&s.core, id, "some of it", has_some).await;
            s.core.pause(id).await.unwrap();
            wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
            assert!(!s.files().is_empty());
            offer(!is_file_first);

            match end {
                "is removed half-way" => {
                    s.core.resume(id).await.unwrap();
                    wait_for(&s.core, id, "some of it", has_some).await;
                    s.core.remove(id, false).await.unwrap();
                    wait_until("nothing is left", || s.files().is_empty()).await;
                }
                "is removed" => {
                    s.core.remove(id, false).await.unwrap();
                    assert_eq!(s.files(), [""; 0], "{case}");
                }
                _ => {
                    if end == "fails first" {
                        s.server.expire("/v.mp4");
                        s.server.expire("/hls/index.m3u8");
                        s.core.resume(id).await.unwrap();
                        wait_for_failure(&s.core, id).await;
                        s.server.add_body("/v.mp4", video.clone(), "\"v\"");
                        serve_stream(&s.server, "/hls/", "");
                    }
                    let_through(&s.server);
                    gate.open();
                    s.core.resume(id).await.unwrap();
                    let done = s.completes(id).await;
                    assert_eq!(done.name, "Sunset.mp4", "{case}");
                    assert_eq!(s.files(), ["Sunset.mp4"], "{case}");
                    let made = std::fs::read(s.path("Sunset.mp4")).unwrap();
                    if is_file_first {
                        assert_eq!(movie(&made), streamed(), "{case}");
                    } else {
                        assert!(made == video, "{case}");
                    }
                }
            }
            s.core.shutdown().await.unwrap();
        }
    }
}

/// The page offers a video as one plain file, and doesn't say that it is
/// protected.
#[tokio::test(flavor = "multi_thread")]
async fn a_protected_file_from_a_page_is_named_and_not_kept() {
    let mut s = Setup::new("own-drm", SIZE).await;
    let site = Site::new(|_| unreachable!());
    s.cfg.extractors = site.registry();
    s.restart(&[]).await;
    let protected = fixture("protected.mp4");
    let body = s.server.add_body("/v.mp4", protected, "\"v\"");
    let file = mp4("720", 720, s.server.url_for("/v.mp4"));
    let offer = file.clone();
    site.set(move |url| page(url, "Sunset", vec![offer.clone()]));
    let id = s.add("/watch/1").await;
    // Once more, as when somebody tries again.
    for _ in 0..2 {
        expect_failure(&s.core, id, FailureKind::Drm).await;
        assert_eq!(s.files(), [""; 0]);
        s.restart(&[]).await;
        let failed = job(&s.core, id).await;
        assert_eq!((failed.downloaded, &*failed.name), (0, "Sunset.mp4"));
        s.core.resume(id).await.unwrap();
        wait_for(&s.core, id, "the end", |j| j.state.is_terminal()).await;
    }
    s.core.remove(id, true).await.unwrap();

    // One that is not goes through as before.
    let clear = s.server.add_body("/v.mp4", fixture("av.mp4"), "\"clear\"");
    let id = s.add("/watch/2").await;
    let saved = s.completes(id).await;
    assert_eq!(std::fs::read(saved.dest.unwrap()).unwrap(), *clear);
    s.core.remove(id, true).await.unwrap();

    // The user's own link to the file, with and without an extractor that
    // knows it.
    s.server.add_body("/watch/v.mp4", body.to_vec(), "\"v\"");
    s.server.add_body("/own.mp4", body.to_vec(), "\"v\"");
    site.set(move |url| {
        let mut file = file.clone();
        file.url = url.clone();
        page(url, "", vec![file])
    });
    for link in ["/watch/v.mp4", "/own.mp4"] {
        let id = s.add(link).await;
        let saved = s.completes(id).await;
        assert_eq!(std::fs::read(saved.dest.unwrap()).unwrap(), *body, "{link}");
    }
    s.core.shutdown().await.unwrap();
}

/// The file that a protected one was to replace is still there.
#[tokio::test(flavor = "multi_thread")]
async fn a_protected_file_replaces_nothing() {
    let mut s = Setup::new("own-drm-replace", SIZE).await;
    let site = Site::new(|_| unreachable!());
    s.cfg.extractors = site.registry();
    s.restart(&[]).await;
    let file = mp4("720", 720, s.server.url_for("/v.mp4"));
    site.set(move |url| page(url, "Sunset", vec![file.clone()]));
    let request = AddRequest {
        filename: Some("mine.mp4".into()),
        replace: true,
        ..AddRequest::new(s.server.url_for("/watch/1"))
    };
    let mine = s.path("mine.mp4");
    std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
    std::fs::write(&mine, "mine").unwrap();

    s.server
        .add_body("/v.mp4", fixture("protected.mp4"), "\"v\"");
    let id = s.core.add(request.clone()).await.unwrap();
    expect_failure(&s.core, id, FailureKind::Drm).await;
    assert_eq!(s.files(), ["mine.mp4"]);
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    // Nor does it go with the job.
    s.core.remove(id, true).await.unwrap();
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");

    // One that is not protected takes its place.
    let clear = s.server.add_body("/v.mp4", fixture("av.mp4"), "\"clear\"");
    let id = s.core.add(request).await.unwrap();
    s.completes(id).await;
    assert_eq!(s.files(), ["mine.mp4"]);
    assert_eq!(std::fs::read(&mine).unwrap(), *clear);
    s.core.shutdown().await.unwrap();
}

/// Its link says nothing, and the title is known.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_without_a_file_is_called_by_its_title() {
    let mut s = Setup::new("own-title", SIZE).await;
    let site = Site::new(|_| unreachable!());
    s.cfg.extractors = site.registry();
    s.restart(&[]).await;
    let dead = mp4("720", 720, s.server.url_for("/gone.mp4"));
    for (title, name) in [("Sun/set\u{1b}", None), ("  ", Some("7f3a"))] {
        let dead = dead.clone();
        site.set(move |url| page(url, title, vec![dead.clone()]));
        let id = s.add("/watch/7f3a").await;
        let (failed, _) = wait_for_failure(&s.core, id).await;
        match name {
            Some(name) => assert_eq!(failed.name, name),
            None => {
                assert!(failed.name.starts_with("Sun"), "{failed:?}");
                assert!(!failed.name.contains(['/', '\u{1b}']), "{failed:?}");
            }
        }
    }
    s.core.shutdown().await.unwrap();
}
