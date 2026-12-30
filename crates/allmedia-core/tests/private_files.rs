//! Nobody but the user can read what an app keeps in its data folder: links
//! hold logins, saved headers hold cookies, the torrent file of a private
//! tracker holds the user's key, and the log, the pictures and the crash
//! reports say what was downloaded.
//!
//! In a file of its own: the app of this test has a log and a panic hook,
//! which are for a whole process, and the rights of new files depend on the
//! process too.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
};

use allmedia_core::{AddRequest, Core, JobState};
use allmedia_extract::{Extraction, types::Thumbnail};
use allmedia_ipc::{Claim, Endpoint, claim};
use allmedia_log::{
    Config,
    crash::{self, About},
};
use allmedia_testkit::{ServerConfig, serve};
use support::{
    torrents::{Seeder, completed, three},
    *,
};

const PNG: &[u8] = include_bytes!("../../allmedia-thumbs/tests/pictures/plain.png");

/// The folder of the test, for the process that is the app.
const PLACE: &str = "ALLMEDIA_CORE_TEST_PRIVATE_FILES";

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

/// Everything in `folder` with its rights, at any depth. The names are from
/// `folder` on, which is `.` itself.
fn rights(folder: &Path) -> BTreeMap<String, u32> {
    fn walk(top: &Path, path: &Path, found: &mut BTreeMap<String, u32>) {
        let name = path.strip_prefix(top).unwrap().display().to_string();
        let name = if name.is_empty() { ".".into() } else { name };
        found.insert(name, mode(path));
        if path.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                walk(top, &entry.unwrap().path(), found);
            }
        }
    }

    let mut found = BTreeMap::new();
    walk(folder, folder, &mut found);
    found
}

/// Whether the user alone can open all of it, except for `folder` itself if
/// that was there before.
fn assert_private(folder: &Path, own: u32) {
    let found = rights(folder);
    for (name, mode) in &found {
        let wanted = match name.as_str() {
            "." => own,
            name if folder.join(name).is_dir() => 0o700,
            _ => 0o600,
        };
        assert_eq!(*mode, wanted, "{name} has {mode:o}, of {found:#?}");
    }
    // It did look at one of each.
    for part in [
        "downloads.sqlite3",
        "downloads.sqlite3.lock",
        "ipc/app",
        "ipc/lock",
        "logs/allmedia.log",
        "crashes/crash-",
        "thumbnails/",
        "torrents/",
    ] {
        let is_there = found
            .keys()
            .any(|name| name.starts_with(part) && !folder.join(name).is_dir());
        assert!(is_there, "no {part} in {found:#?}");
    }
}

#[test]
fn everything_an_app_keeps_is_for_its_user_only() {
    let dir = temp_dir("private-files");
    // As most systems have it: others may read what a program makes, unless
    // it says no.
    let run = Command::new("/bin/sh")
        .args(["-c", "umask 022 && exec \"$0\" \"$@\""])
        .arg(env::current_exe().unwrap())
        .args(["--exact", "the_app", "--nocapture"])
        .env(PLACE, &*dir)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&run.stdout);
    let err = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{out}\n{err}");
    assert!(out.contains("the app has run"), "{out}\n{err}");
}

/// Not a test of its own: the app of the test above, which starts it in a
/// process of its own.
#[tokio::test(flavor = "multi_thread")]
async fn the_app() {
    let Some(place) = env::var_os(PLACE).map(PathBuf::from) else {
        return;
    };
    let about = About {
        name: "Test App",
        version: "1.2.3",
    };
    let (control, control_file) = (place.join("control"), place.join("control/file"));
    fs::create_dir(&control).unwrap();
    fs::write(&control_file, "").unwrap();
    assert_eq!((mode(&control), mode(&control_file)), (0o755, 0o644));
    // The user's own.
    let downloads = place.join("downloads");
    fs::create_dir(&downloads).unwrap();

    // In the order of a start of the app, into a folder that isn't there.
    let above = place.join("above");
    let data = above.join("data");
    let endpoint = Endpoint::new(&data).unwrap();
    let Claim::Primary(listener) = claim(&endpoint).await.unwrap() else {
        panic!("another app runs");
    };
    let crashes = crash::install(data.join("crashes"), about);
    allmedia_log::init(Config::new(data.join("logs").join("allmedia.log"))).unwrap();

    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let (picture, video) = (server.url_for("/t.png"), server.url());
    let site = Site::new(move |url| {
        let mut info = media(url, "Sunset", vec![mp4("hd", 1080, video.clone())]);
        info.thumbnails = vec![Thumbnail {
            url: picture.clone(),
            width: None,
            height: None,
        }];
        Ok(Extraction::Media(Box::new(info)))
    });
    let mut cfg = config(&place);
    cfg.database = Some(data.join("downloads.sqlite3"));
    cfg.extractors = site.registry();
    let torrent = three("Private");
    let seeder = Seeder::new(&place, &torrent).await;
    let torrents = data.join("torrents");
    let mut kept = None;

    // Once with a folder that was made here, and once with one that the user
    // has opened to others since.
    for (page, own) in [("/watch/1", 0o700), ("/watch/2", 0o755)] {
        if page == "/watch/2" {
            fs::set_permissions(&data, fs::Permissions::from_mode(own)).unwrap();
            // An older version of the app has left these so.
            for entry in fs::read_dir(&torrents).unwrap() {
                let path = entry.unwrap().path();
                fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
            }
            fs::set_permissions(&torrents, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // When the state of the torrent was saved last.
        let saved = |id| {
            let state = fs::metadata(torrents.join(format!("{id}.resume")));
            state.and_then(|state| state.modified()).ok()
        };
        let before = kept.and_then(saved);
        let core = Core::spawn(cfg.clone()).await.unwrap();
        let mut request = AddRequest::new(format!("{}{page}", server.base));
        request.headers = vec![("Cookie".into(), "sid=s3cr3t".into())];
        let id = core.add(request).await.unwrap();
        let done = wait_for(&core, id, "the file and its picture", |j| {
            j.state == JobState::Completed && j.details.picture.is_some()
        })
        .await;
        let id = match kept {
            Some(id) => id,
            None => {
                let magnet = torrent.magnet(seeder.address);
                let id = core.add(AddRequest::new(magnet)).await.unwrap();
                *kept.insert(id)
            }
        };
        completed(&core, id).await;
        // That follows when the disk has the files, and then nothing more is
        // written.
        wait_until("the state of the torrent", || saved(id) > before).await;
        for kind in ["torrent", "resume", "made"] {
            assert!(torrents.join(format!("{id}.{kind}")).exists(), "{kind}");
        }
        assert!(thread::spawn(|| panic!("one download")).join().is_err());

        // While it runs, with the log of the database.
        assert!(data.join("downloads.sqlite3-wal").exists());
        assert_private(&data, own);
        core.shutdown().await.unwrap();
        assert!(!data.join("downloads.sqlite3-wal").exists());
        assert_private(&data, own);

        // What was downloaded is the user's to share.
        assert_eq!(mode(&done.dest.unwrap()), mode(&control_file));
    }
    assert_eq!(mode(&above), mode(&control));
    assert_eq!(mode(&downloads), mode(&control));
    seeder.core.shutdown().await.unwrap();
    listener.close().await;
    crashes.ended();
    println!("the app has run");
}
