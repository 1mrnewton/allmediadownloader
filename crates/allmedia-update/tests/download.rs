//! Downloads: whole ones, and all that can go wrong with them.

#![allow(clippy::unwrap_used, unreachable_pub, dead_code)]

mod support;

use std::{
    env, fs,
    future::{pending, ready},
    path::Path,
    time::Duration,
};

use allmedia_net::Url;
use allmedia_testkit::body_salted;
use allmedia_update::{Check, Error, Ready, Release, Updates};
use support::{FILE, Site, available};
use tokio::sync::Notify;

const LEN: usize = 1024 * 1024;

/// Slow enough to do something in the middle.
fn slow(site: &Site) {
    let delay = Duration::from_millis(3);
    site.server.set_chunk_delay(FILE, delay);
}

fn fast(site: &Site) {
    site.server.set_chunk_delay(FILE, Duration::ZERO);
}

/// Downloads until about a third has arrived, and is cut off there. Returns
/// how much there is.
async fn cut_off(site: &Site) -> u64 {
    slow(site);
    let app = site.app();
    let release = available(app.check().await);
    let mut last = 0;
    let progress = |got| {
        last = got;
        if got > release.size() / 3 {
            site.server.cut_connections();
        }
    };
    let error = app.download(&release, progress, pending()).await;
    let error = error.unwrap_err();
    assert!(matches!(error, Error::Net(_)), "{error:?}");
    fast(site);
    assert!(last > release.size() / 3 && last < release.size());
    let part = site.folder.only(".part");
    assert_eq!(fs::metadata(part).unwrap().len(), last, "nothing is lost");
    last
}

async fn ready_after_a_restart(site: &Site) -> Option<Ready> {
    site.app().ready().await.unwrap()
}

#[tokio::test]
async fn a_release_is_downloaded_once_and_found_after_a_restart() {
    let site = Site::new("whole", LEN).await;
    let app = site.app();
    let release = available(app.check().await);
    assert_eq!(app.ready().await.unwrap(), None);
    let mut told = Vec::new();
    let got = app.download(&release, |got| told.push(got), pending());
    let got = got.await.unwrap();
    assert_eq!(got.version.to_string(), "0.2.0");
    assert_eq!(fs::read(&got.path).unwrap(), *site.file);
    assert_eq!(got.path.extension().unwrap(), "dmg");
    assert!(got.path.starts_with(&site.folder.0));
    assert!(told.is_sorted() && told[0] == 0 && told[told.len() - 1] == LEN as u64);
    let sent = site.asked()[0].clone();
    assert_eq!(sent.header("accept-encoding"), Some("identity"));

    assert_eq!(ready_after_a_restart(&site).await, Some(got.clone()));
    assert_eq!(got.news(), release.news());
    // Asked for again, it is there.
    assert_eq!(site.download().await.unwrap(), got);
    assert_eq!(site.asked().len(), 1);
    let names = site.folder.names();
    assert_eq!(names.len(), 3, "{names:?}");

    // Then the new version runs.
    let mut config = site.config();
    config.version = "0.2.0".parse().unwrap();
    let updated = Updates::new(config);
    assert_eq!(updated.ready().await.unwrap(), None);
    updated.clean().await.unwrap();
    assert_eq!(site.folder.names(), ["manifest.signed", "seen.json"]);
}

/// Whatever the umask of the process is: these rights are asked for, and a
/// umask can only take away.
#[cfg(unix)]
#[tokio::test]
async fn what_is_written_is_for_the_user_only() {
    use std::os::unix::fs::PermissionsExt;

    let site = Site::new("private", LEN).await;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let all = || {
        assert_eq!(mode(&site.folder.0), 0o700);
        let entries = fs::read_dir(&site.folder.0).unwrap();
        let paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
        for path in &paths {
            assert_eq!(mode(path), 0o600, "{}", path.display());
        }
        paths.len()
    };
    // The manifest, the note, two locks and a part.
    cut_off(&site).await;
    assert_eq!(all(), 5);
    site.download().await.unwrap();
    assert_eq!(all(), 5);
}

#[tokio::test]
async fn a_download_that_was_cut_off_goes_on() {
    let site = Site::new("cut", LEN).await;
    let had = cut_off(&site).await;
    assert_eq!(ready_after_a_restart(&site).await, None);
    // What is to go on is not old.
    site.app().clean().await.unwrap();

    let app = site.app();
    let release = available(app.check().await);
    let mut told = Vec::new();
    let got = app.download(&release, |got| told.push(got), pending());
    let got = got.await.unwrap();
    assert_eq!(told[0], had);
    assert_eq!(site.ranges(), [None, Some(format!("bytes={had}-"))]);
    assert_eq!(fs::read(got.path).unwrap(), *site.file);
    assert_eq!(site.folder.names().len(), 3);
}

#[tokio::test]
async fn a_server_without_ranges_sends_all_of_it_again() {
    let site = Site::new("no-ranges", LEN).await;
    let had = cut_off(&site).await;
    let ranges = &site.server.state.ranges;
    ranges.store(false, std::sync::atomic::Ordering::SeqCst);
    let app = site.app();
    let release = available(app.check().await);
    let mut told = Vec::new();
    let got = app.download(&release, |got| told.push(got), pending());
    assert_eq!(fs::read(got.await.unwrap().path).unwrap(), *site.file);
    assert_eq!(told[..2], [had, 0]);
}

/// The process ended between the last byte and the new name.
#[tokio::test]
async fn a_part_that_is_whole_is_only_put_in_place() {
    let site = Site::new("last-step", LEN).await;
    let got = site.download().await.unwrap();
    let mut part = got.path.clone().into_os_string();
    part.push(".part");
    fs::rename(&got.path, &part).unwrap();
    assert_eq!(site.download().await.unwrap(), got);
    assert_eq!(site.asked().len(), 1);

    // As long, or longer, and not the file: it starts anew.
    for bad in [body_salted(LEN, 9), body_salted(LEN + 1, 0)] {
        fs::remove_file(&got.path).unwrap();
        fs::write(&part, bad).unwrap();
        assert_eq!(site.download().await.unwrap(), got);
        assert_eq!(fs::read(&got.path).unwrap(), *site.file);
        assert_eq!(site.ranges().last(), Some(&None));
    }
}

#[tokio::test]
async fn a_file_with_the_wrong_hash_is_deleted_and_never_given_out() {
    let site = Site::new("hash", LEN).await;
    let had = cut_off(&site).await;
    // As long as the real one.
    site.server.add_file(FILE, LEN, "\"x\"");
    for from in [Some(format!("bytes={had}-")), None] {
        let error = site.download().await.unwrap_err();
        assert!(matches!(error, Error::WrongHash), "{error:?}");
        assert_eq!(site.ranges().last(), Some(&from));
        assert_eq!(site.folder.names(), ["manifest.signed", "seen.json"]);
        assert_eq!(ready_after_a_restart(&site).await, None);
    }
    site.server.add_body(FILE, site.file.to_vec(), "\"f\"");
    site.download().await.unwrap();
}

#[tokio::test]
async fn a_file_that_is_too_long_is_stopped_at_its_size() {
    let site = Site::new("long", LEN).await;
    // One that says so.
    site.server.add_file(FILE, LEN + 1, "\"x\"");
    let error = site.download().await.unwrap_err();
    let (size, long) = (LEN as u64, LEN as u64 + 1);
    assert!(
        matches!(error, Error::WrongSize { expected, found: Some(found) } if (expected, found) == (size, long)),
        "{error:?}"
    );

    // One that does not, and is much longer.
    site.server.add_stream(FILE, 40 * LEN);
    let app = site.app();
    let release = available(app.check().await);
    let mut most = 0;
    let result = app.download(&release, |got| most = got, pending()).await;
    let error = result.unwrap_err();
    assert!(
        matches!(error, Error::WrongSize { found: None, .. }),
        "{error:?}"
    );
    assert!(most <= size, "{most}");
    assert_eq!(site.folder.names(), ["manifest.signed", "seen.json"]);
    let sent = site.server.state.bytes_served_on(FILE);
    assert!(sent < 30 * size, "it went on reading: {sent}");
}

#[tokio::test]
async fn a_file_that_is_too_short_is_not_ready() {
    let site = Site::new("short", LEN).await;
    site.server.add_file(FILE, LEN - 1, "\"x\"");
    let announced = site.download().await.unwrap_err();
    site.server.add_stream(FILE, LEN - 1);
    let silent = site.download().await.unwrap_err();
    for error in [announced, silent] {
        assert!(
            matches!(error, Error::WrongSize { found: Some(found), .. } if found == LEN as u64 - 1),
            "{error:?}"
        );
    }
    assert_eq!(ready_after_a_restart(&site).await, None);
}

/// Such as the login page of a network, of which nothing says how long it is.
#[tokio::test]
async fn a_short_reply_without_a_length_is_not_kept_as_a_part() {
    let site = Site::new("short-page", LEN).await;
    // With nothing there yet, and in place of the rest of a file.
    for with_part in [false, true] {
        if with_part {
            cut_off(&site).await;
        }
        site.server.add_stream(FILE, 5000);
        let error = site.download().await.unwrap_err();
        assert!(
            matches!(
                error,
                Error::WrongSize {
                    found: Some(5000),
                    ..
                }
            ),
            "{error:?}"
        );
        assert_eq!(site.folder.names(), ["manifest.signed", "seen.json"]);

        // The next try is right at once.
        site.server.add_body(FILE, site.file.to_vec(), "\"f\"");
        let got = site.download().await.unwrap();
        assert_eq!(site.ranges().last(), Some(&None));
        assert_eq!(fs::read(&got.path).unwrap(), *site.file);
        fs::remove_file(got.path).unwrap();
    }
}

#[tokio::test]
async fn another_page_at_the_address_does_not_cost_the_part() {
    let site = Site::new("page", LEN).await;
    let had = cut_off(&site).await;
    site.server
        .add_body(FILE, b"<html>Log in here".to_vec(), "");
    let error = site.download().await.unwrap_err();
    assert!(matches!(error, Error::WrongSize { .. }), "{error:?}");
    site.server.expire(FILE);
    let error = site.download().await.unwrap_err();
    assert!(matches!(&error, Error::Net(e) if e.status().is_some()));

    site.server.add_body(FILE, site.file.to_vec(), "\"f\"");
    site.download().await.unwrap();
    assert_eq!(site.ranges().last(), Some(&Some(format!("bytes={had}-"))));
}

#[tokio::test]
async fn a_cancel_stops_it_and_the_next_call_goes_on_at_once() {
    let site = Site::new("cancel", LEN).await;
    let app = site.app();
    let release = available(app.check().await);
    let error = app.download(&release, |_| {}, ready(())).await.unwrap_err();
    assert!(matches!(error, Error::Cancelled));
    assert!(site.asked().is_empty(), "stopped before it began");

    slow(&site);
    let stop = Notify::new();
    let mut last = 0;
    let progress = |got| {
        last = got;
        if got > release.size() / 2 {
            stop.notify_one();
        }
    };
    let result = app.download(&release, progress, stop.notified()).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(last < release.size());
    fast(&site);
    let got = app.download(&release, |_| {}, pending()).await.unwrap();
    assert_eq!(fs::read(got.path).unwrap(), *site.file);
    assert_eq!(site.ranges(), [None, Some(format!("bytes={last}-"))]);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_download_goes_on_at_a_time() {
    let site = Site::new("busy", LEN).await;
    slow(&site);
    let (app, other) = (site.app(), site.app());
    let release = available(app.check().await);
    let begun = std::sync::Arc::new(Notify::new());
    let first = tokio::spawn({
        let (release, begun) = (release.clone(), begun.clone());
        async move {
            let progress = |got| {
                if got > 0 {
                    begun.notify_one();
                }
            };
            app.download(&release, progress, pending()).await
        }
    });
    begun.notified().await;
    let second = other.download(&release, |_| {}, pending()).await;
    assert!(matches!(second, Err(Error::Busy)), "{second:?}");
    assert!(matches!(other.clean().await, Err(Error::Busy)));
    assert_eq!(other.ready().await.unwrap(), None);

    // Dropped in the middle, it lets go as soon as its last write has ended.
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    fast(&site);
    let asked = std::time::Instant::now();
    let got = loop {
        match other.download(&release, |_| {}, pending()).await {
            Err(Error::Busy) if asked.elapsed() < Duration::from_secs(10) => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            result => break result.unwrap(),
        }
    };
    assert_eq!(fs::read(got.path).unwrap(), *site.file);
}

#[tokio::test]
async fn a_file_that_was_changed_on_the_disk_is_not_given_out() {
    let site = Site::new("changed", LEN).await;
    let mut flipped = site.file.to_vec();
    flipped[LEN / 2] ^= 1;
    let longer = [&site.file[..], b"x"].concat();
    for bad in [&flipped[..], &site.file[1..], &longer, b""] {
        let app = site.app();
        let got = site.download().await.unwrap();
        assert_eq!(app.ready().await.unwrap(), Some(got.clone()));
        fs::write(&got.path, bad).unwrap();
        assert_eq!(app.ready().await.unwrap(), None);
        assert!(!got.path.exists());
    }

    // Nor is the word of a changed manifest taken for it.
    let got = site.download().await.unwrap();
    fs::write(&got.path, &flipped).unwrap();
    let forged = site.manifest_for("0.2.0", &site.server.url_for(FILE), &flipped);
    let forged = support::sign(&support::test_key(), 1, &forged);
    fs::write(site.folder.file("manifest.signed"), forged).unwrap();
    assert_eq!(ready_after_a_restart(&site).await, None);
}

#[tokio::test]
async fn only_what_the_newest_manifest_offers_is_ready() {
    let site = Site::new("newest", LEN).await;
    let old: Release = site.release().await;
    let got = site.download().await.unwrap();

    // The same version with another content.
    let other = site.server.add_file("/other.dmg", LEN, "\"o\"");
    let url = site.server.url_for("/other.dmg");
    site.publishes_json(2, &site.manifest_for("0.2.0", &url, &other));
    let new = site.release().await;
    assert_eq!(ready_after_a_restart(&site).await, None);
    let error = site.app().download(&old, |_| {}, pending()).await;
    let error = error.unwrap_err();
    assert!(matches!(error, Error::Replaced), "{error:?}");
    let replaced = site.app().download(&new, |_| {}, pending()).await.unwrap();
    assert_ne!(replaced.path, got.path);
    site.app().clean().await.unwrap();
    assert!(!got.path.exists() && replaced.path.exists());
    assert_eq!(ready_after_a_restart(&site).await, Some(replaced));

    // Taken back: the newest version is the one that runs.
    site.publishes(3, "0.1.0");
    let check = site.app().check().await.unwrap();
    assert_eq!(check, Check::UpToDate);
    assert_eq!(ready_after_a_restart(&site).await, None);
    site.app().clean().await.unwrap();
    assert_eq!(site.folder.names(), ["manifest.signed", "seen.json"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_manifest_during_a_download_decides() {
    let site = Site::new("meanwhile", LEN).await;
    let unreadable = r#"{"format": 2}"#.to_owned();
    let other = site.server.url_for("/other.dmg");
    let other = site.manifest_for("0.2.0", &other, &body_salted(LEN, 9));
    // What comes while it is under way, and whether that still has the file.
    for (serial, json, offered) in [
        (2, site.manifest("0.1.0"), false),
        (4, other.clone(), false),
        // A slip that was corrected under the same number.
        (5, other, false),
        (8, unreadable, false),
        // Says more, and the same about this file.
        (
            10,
            site.manifest("0.2.0").replace("2026-12-25", "2026-12-26"),
            true,
        ),
        // The file needs a certain system, and that is there, or not.
        (12, site.manifest_with(r#""min_os": "13.3""#), true),
        (14, site.manifest_with(r#""min_os": "99""#), false),
    ] {
        let first = if serial == 5 { 5 } else { serial - 1 };
        site.publishes(first, "0.2.0");
        let release = site.release().await;
        let gate = site.server.hold(FILE, LEN as u64 / 2);
        let app = site.app();
        let download = tokio::spawn(async move { app.download(&release, |_| {}, pending()).await });
        gate.holds(1).await;
        site.publishes_json(serial, &json);
        let _ = site.app().check().await;
        gate.open();
        let result = download.await.unwrap();
        let ready = ready_after_a_restart(&site).await;
        if offered {
            let ready = ready.unwrap();
            assert_eq!(ready.path, result.unwrap().path, "{serial}");
            // Or the next download would be done before it began.
            fs::remove_file(ready.path).unwrap();
        } else {
            assert!(matches!(result, Err(Error::Replaced)), "{result:?}");
            assert_eq!(ready, None);
            let names = site.folder.names();
            assert_eq!(names, ["manifest.signed", "seen.json"], "{serial}");
        }
    }
}

/// The newer manifest is being written just when the download ends. Its number
/// is noted a moment before it is there itself, and this goes through that
/// moment in small steps. If the two were looked at in between, some of these
/// downloads would be thrown away, and some would not be found.
#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_that_arrives_at_the_end_costs_no_download() {
    const TRIES: u32 = 300;
    let site = Site::new("sweep", 8 * 1024).await;
    let mut lost = Vec::new();
    for n in 0..TRIES {
        let serial = 2 * u64::from(n) + 1;
        site.publishes(serial, "0.2.0");
        let release = site.release().await;
        let gate = site.server.hold(FILE, 4 * 1024);
        let (app, other) = (site.app(), site.app());
        let download = tokio::spawn(async move { app.download(&release, |_| {}, pending()).await });
        gate.holds(1).await;
        site.publishes(serial + 1, "0.2.0");
        let check = tokio::spawn(async move { other.check().await });
        tokio::time::sleep(Duration::from_micros(40) * n).await;
        gate.open();
        match download.await.unwrap() {
            Ok(got) => {
                let found = site.app().ready().await.unwrap();
                if found.as_ref() != Some(&got) {
                    lost.push(format!("{n}: not found"));
                }
                fs::remove_file(got.path).unwrap();
            }
            Err(e) => lost.push(format!("{n}: {e}")),
        }
        available(check.await.unwrap());
    }
    assert!(lost.is_empty(), "{} of {TRIES}: {lost:?}", lost.len());
}

/// The same moment, held open: another process has noted the number of a newer
/// manifest and not written the manifest yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_ready_file_is_found_while_a_manifest_is_written() {
    let site = Site::new("writing", LEN).await;
    let got = site.download().await.unwrap();
    // What the other process is about to leave in the folder.
    site.publishes(2, "0.2.0");
    let theirs = support::Folder::new("writing-theirs");
    let config = support::config(&theirs.0, &site.url(), &site.key);
    available(Updates::new(config).check().await);

    let lock = fs::File::open(site.folder.file("manifest.lock")).unwrap();
    lock.lock().unwrap();
    fs::copy(theirs.file("seen.json"), site.folder.file("seen.json")).unwrap();
    let app = site.app();
    let ready = tokio::spawn(async move { app.ready().await });
    // Only a `ready` that does not wait can be affected by this.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let manifest = "manifest.signed";
    fs::copy(theirs.file(manifest), site.folder.file(manifest)).unwrap();
    lock.unlock().unwrap();
    assert_eq!(ready.await.unwrap().unwrap(), Some(got));
}

/// What a caller has from `ready` may be kept while the user is asked.
#[tokio::test]
async fn a_ready_file_holds_nothing_back() {
    let site = Site::new("held", LEN).await;
    site.download().await.unwrap();
    let app = site.app();
    let held = app.ready().await.unwrap().unwrap();

    let other = site.app();
    other.clean().await.unwrap();
    assert!(held.path.exists(), "it is still offered");
    let release = available(other.check().await);
    let again = other.download(&release, |_| {}, pending()).await.unwrap();
    assert_eq!(again, held);
    assert_eq!(site.asked().len(), 1, "it was there");

    // Nor does it need the lock, so nobody is busy while it reads the file.
    let lock = fs::File::open(site.folder.file("download.lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(app.ready().await.unwrap().as_ref(), Some(&held));
    assert!(matches!(other.clean().await, Err(Error::Busy)));
    // A bad file stays for whoever has the lock, and is not given out.
    fs::write(&held.path, "changed").unwrap();
    assert_eq!(app.ready().await.unwrap(), None);
    assert!(held.path.exists());
    lock.unlock().unwrap();
    assert_eq!(app.ready().await.unwrap(), None);
    assert!(!held.path.exists());

    // Taken back: `clean` deletes the file, whoever still has its path.
    let held = other.download(&release, |_| {}, pending()).await.unwrap();
    site.publishes(2, "0.1.0");
    assert_eq!(other.check().await.unwrap(), Check::UpToDate);
    other.clean().await.unwrap();
    assert!(!held.path.exists());
    assert_eq!(app.ready().await.unwrap(), None);
}

#[tokio::test]
async fn a_file_is_not_taken_over_plain_http() {
    let site = Site::new("file-http", LEN).await;
    let named = site.server.url_for(FILE).to_string();
    let named = named.replace("127.0.0.1", "localhost");
    let link = site.server.redirect("/r.dmg", &named);
    site.publishes_json(2, &site.manifest_for("0.2.0", &link, &site.file));
    let error = site.download().await.unwrap_err();
    assert!(matches!(error, Error::Insecure(_)), "{error:?}");

    let link = site
        .server
        .redirect("/r.dmg", site.server.url_for(FILE).as_str());
    site.publishes_json(3, &site.manifest_for("0.2.0", &link, &site.file));
    site.download().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_that_can_not_be_written_is_reported() {
    use std::os::unix::fs::PermissionsExt;

    let site = Site::new("read-only", LEN).await;
    let release = site.release().await;
    let allow = |mode| fs::set_permissions(&site.folder.0, PermissionsExt::from_mode(mode));
    allow(0o555).unwrap();
    let result = site.app().download(&release, |_| {}, pending()).await;
    allow(0o755).unwrap();
    let error = result.unwrap_err();
    assert!(matches!(error, Error::Folder { .. }), "{error:?}");
    assert!(site.asked().is_empty());
    site.download().await.unwrap();
}

const FULL_FOLDER: &str = "ALLMEDIA_UPDATE_TEST_FULL_FOLDER";
const FULL_SOURCE: &str = "ALLMEDIA_UPDATE_TEST_FULL_SOURCE";
const FULL_KEY: &str = "ALLMEDIA_UPDATE_TEST_FULL_KEY";

/// Not a test of its own: what [`a_full_disk_is_reported_and_costs_nothing`]
/// runs in a process that can't write large files.
#[tokio::test]
async fn download_on_a_full_disk() {
    let Ok(folder) = env::var(FULL_FOLDER) else {
        return;
    };
    let source: Url = env::var(FULL_SOURCE).unwrap().parse().unwrap();
    let mut config = support::config(Path::new(&folder), &source, &support::test_key());
    config.keys = vec![env::var(FULL_KEY).unwrap().parse().unwrap()];
    let app = Updates::new(config);
    let release = available(app.check().await);
    let error = app.download(&release, |_| {}, pending()).await;
    let error = error.unwrap_err();
    assert!(matches!(error, Error::Folder { .. }), "{error:?}");
    assert_eq!(app.ready().await.unwrap(), None);
    println!("reported: {error}");
}

/// A limit on the size of a file, set by the shell for one process, does what
/// a full disk does: a write that goes over it lands in part or fails.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_is_reported_and_costs_nothing() {
    let site = Site::new("full", LEN).await;
    let mut other = std::process::Command::new("/bin/sh");
    // The signal that comes with the limit would end the process; a full disk
    // sends none. 1000 blocks have 512 or 1024 bytes each, by the shell.
    other
        .args(["-c", "trap '' XFSZ; ulimit -f 1000; exec \"$0\" \"$@\""])
        .arg(env::current_exe().unwrap())
        .args(["--exact", "download_on_a_full_disk", "--nocapture"])
        .env(FULL_FOLDER, &site.folder.0)
        .env(FULL_SOURCE, site.url().as_str())
        .env(FULL_KEY, site.key.public().to_string());
    let run = tokio::task::spawn_blocking(move || other.output());
    let run = run.await.unwrap().unwrap();
    let said = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && said.contains("reported"), "{said}");

    // There is room again.
    let part = fs::metadata(site.folder.only(".part")).unwrap().len();
    assert!(part > 0 && part < LEN as u64, "{part}");
    let got = site.download().await.unwrap();
    assert_eq!(fs::read(got.path).unwrap(), *site.file);
    assert_eq!(site.ranges(), [None, Some(format!("bytes={part}-"))]);
}
