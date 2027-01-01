//! Nobody but its owner can read a database: its links can hold logins, and
//! its headers cookies.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::{
    fs::{self, Permissions},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};

use allmedia_store::{JobRecord, Store};

/// What an older version of the app made its files and folders with.
const OLD_FILE: u32 = 0o644;
const OLD_FOLDER: u32 = 0o755;

/// An empty folder for one test, deleted when it passes.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("store-private-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        allow(&dir, OLD_FOLDER);
        Self(dir)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn allow(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

/// The files in a folder by name, with their modes.
fn modes(folder: &Path) -> Vec<(String, u32)> {
    let mut files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap())
        .map(|entry| {
            (
                entry.file_name().into_string().unwrap(),
                mode(&entry.path()),
            )
        })
        .collect();
    files.sort();
    files
}

/// The files of a database that is open, all closed to others.
fn private_files() -> Vec<(String, u32)> {
    ["", "-shm", "-wal", ".lock"]
        .map(|end| (format!("amd.sqlite3{end}"), 0o600))
        .to_vec()
}

fn job_with_a_login() -> JobRecord {
    let mut job = JobRecord::new("https://me:s3cr3t@a.test/f", "/dl");
    job.headers = vec![("Cookie".into(), "sid=s3cr3t".into())];
    job
}

#[tokio::test]
async fn a_new_database_is_for_its_owner_only() {
    let folder = Folder::new("new");
    // How the system makes a folder here.
    fs::create_dir(folder.join("control")).unwrap();
    let above = folder.join("above");
    let data = above.join("data");
    let db = data.join("amd.sqlite3");

    let store = Store::open(&db).unwrap();
    store.insert_job(job_with_a_login()).await.unwrap();
    assert_eq!(modes(&data), private_files());
    assert_eq!(mode(&data), 0o700);
    assert_eq!(mode(&above), mode(&folder.join("control")));

    store.close().await;
    let left = [("amd.sqlite3", 0o600), ("amd.sqlite3.lock", 0o600)];
    assert_eq!(modes(&data), left.map(|(name, mode)| (name.into(), mode)));
}

#[tokio::test]
async fn one_of_an_older_version_is_closed_with_its_log_and_keeps_its_jobs() {
    let folder = Folder::new("older");
    let (before, after) = (folder.join("before"), folder.join("after"));
    let job = job_with_a_login();
    let store = Store::open(&before.join("amd.sqlite3")).unwrap();
    store.insert_job(job.clone()).await.unwrap();

    // As it is on the disk when the app is killed: the job is in the log.
    fs::create_dir(&after).unwrap();
    allow(&after, OLD_FOLDER);
    for (name, _) in modes(&before) {
        fs::copy(before.join(&name), after.join(&name)).unwrap();
        allow(&after.join(&name), OLD_FILE);
    }
    let log = after.join("amd.sqlite3-wal");
    assert!(fs::metadata(log).unwrap().len() > 0);
    drop(store);

    let store = Store::open(&after.join("amd.sqlite3")).unwrap();
    assert_eq!(modes(&after), private_files());
    assert_eq!(store.list_jobs().await.unwrap(), [job]);
    assert_eq!(mode(&after), OLD_FOLDER, "it may be a folder of the user's");
}

#[tokio::test]
async fn a_database_behind_a_link_is_closed_where_it_is() {
    let folder = Folder::new("link");
    let real = folder.join("real");
    let link = folder.join("link.sqlite3");
    fs::create_dir(&real).unwrap();
    allow(&real, OLD_FOLDER);
    symlink(real.join("amd.sqlite3"), &link).unwrap();
    // The first time the link leads to nothing yet, and the lock is beside it.
    for old in [false, true] {
        let mut expected = private_files();
        if old {
            for (name, _) in modes(&real) {
                allow(&real.join(name), OLD_FILE);
            }
        } else {
            expected.pop();
        }
        let store = Store::open(&link).unwrap();
        store.set_setting("a", "b").await.unwrap();
        assert_eq!(modes(&real), expected, "old: {old}");
        store.close().await;
    }
    assert_eq!(mode(&folder.join("link.sqlite3.lock")), 0o600);
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(mode(&real), OLD_FOLDER);
}

/// Where the app's data goes is up to the user.
#[tokio::test]
async fn a_data_folder_behind_a_link_is_used_and_keeps_its_rights() {
    let folder = Folder::new("folder-link");
    let (disk, data) = (folder.join("disk"), folder.join("data"));
    fs::create_dir(&disk).unwrap();
    allow(&disk, OLD_FOLDER);
    symlink(&disk, &data).unwrap();
    let store = Store::open(&data.join("amd.sqlite3")).unwrap();
    assert_eq!(modes(&disk), private_files());
    store.close().await;
    assert_eq!(mode(&disk), OLD_FOLDER);
}

/// Rights are taken away and none are given.
#[test]
fn a_database_that_may_not_be_written_stays_so() {
    let folder = Folder::new("read-only");
    let db = folder.join("amd.sqlite3");
    drop(Store::open(&db).unwrap());
    allow(&db, 0o444);
    let _ = Store::open(&db);
    assert_eq!(mode(&db), 0o400);
}
