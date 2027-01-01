//! The manifest: which one is believed, and what it means for this version.

#![allow(clippy::unwrap_used, unreachable_pub, dead_code)]

mod support;

use std::{env, fs, process::Command, time::Duration};

use allmedia_net::Url;
use allmedia_signed::{Kind, MAX_LEN, SigningKey};
use allmedia_testkit::{ServerConfig, serve};
use allmedia_update::{Check, Error, OsVersion, Refusal, System, Unfit, Updates};
use support::{FILE, Site, available, config, sign, test_key};

#[tokio::test]
async fn only_a_newer_version_is_offered() {
    let site = Site::new("newer", 10).await;
    for (serial, version, newer) in [
        (1, "0.0.9", false),
        (2, "0.1.0-rc.1", false),
        (3, "0.1.0", false),
        (4, "0.1.0+build.7", false),
        (5, "0.1.1-beta.1", true),
        (6, "0.1.1", true),
        (7, "0.10.0", true),
    ] {
        site.publishes(serial, version);
        let check = site.app().check().await.unwrap();
        if newer {
            let release = available(Ok(check));
            assert_eq!(release.version().to_string(), version);
            assert_eq!(release.size(), 10);
            assert_eq!(release.news().date, "2026-12-25");
            let notes = format!("https://files.example/{version}.html");
            assert_eq!(release.news().notes.as_str(), notes);
        } else {
            assert_eq!(check, Check::UpToDate, "{version}");
        }
    }
    assert!(site.asked().is_empty(), "a check downloads nothing");
}

#[tokio::test]
async fn a_version_without_a_way_there_is_told_all_the_same() {
    let site = Site::new("no-way", 10).await;
    let mut config = site.config();
    for system in [Some(System::LinuxX86_64), None] {
        config.system = system;
        let check = Updates::new(config.clone()).check().await.unwrap();
        let Check::NotForThisSystem(news, Unfit::NoFile) = check else {
            panic!("{check:?}");
        };
        assert_eq!(news.version.to_string(), "0.2.0");
    }

    for (serial, from, enough) in [(2, "0.1.0", true), (3, "0.1.1", false)] {
        let json = site.manifest("0.2.0");
        let json = json.replacen('{', &format!(r#"{{"direct_from": "{from}", "#), 1);
        site.publishes_json(serial, &json);
        let check = site.app().check().await.unwrap();
        match check {
            Check::Available(_) => assert!(enough),
            Check::TooOld(news) => assert!(!enough && news.version.to_string() == "0.2.0"),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_version_that_does_not_run_here_is_not_offered() {
    let site = Site::new("min-os", 10).await;
    let os = |text: &str| Some(text.parse::<OsVersion>().unwrap());
    let check = async |this| {
        let mut config = site.config();
        config.os = this;
        Updates::new(config).check().await.unwrap()
    };
    // As every manifest before: nothing is asked of the system.
    for this in [os("13.2.1"), None] {
        available(Ok(check(this).await));
    }

    // This version could not go there directly either. But by hand it would
    // not run, so that is what counts.
    let json = site.manifest_with(r#""min_os": "13.3""#);
    let old = json.replacen('{', r#"{"direct_from": "0.1.1", "#, 1);
    for (serial, json) in [(2, &json), (3, &old)] {
        site.publishes_json(serial, json);
        for (this, why) in [
            (
                os("13.2.1"),
                "it needs version 13.3 of the system, and this is 13.2.1",
            ),
            (
                os("10.15.7"),
                "it needs version 13.3 of the system, and this is 10.15.7",
            ),
            (
                None,
                "it needs version 13.3 of the system, and which one this is can't be told",
            ),
        ] {
            let check = check(this).await;
            let Check::NotForThisSystem(news, unfit) = check else {
                panic!("{check:?}");
            };
            assert_eq!(news.version.to_string(), "0.2.0");
            assert_eq!(unfit.to_string(), why);
        }
    }
    site.publishes_json(4, &json);
    for this in ["13.3", "13.3.1", "26.0"] {
        available(Ok(check(os(this)).await));
    }

    // What was downloaded is not ready on a system that it does not run on.
    site.download().await.unwrap();
    let mut config = site.config();
    assert!(
        Updates::new(config.clone())
            .ready()
            .await
            .unwrap()
            .is_some()
    );
    config.os = os("13.2");
    assert_eq!(Updates::new(config).ready().await.unwrap(), None);
}

#[tokio::test]
async fn what_is_not_a_good_manifest_is_refused() {
    let site = Site::new("refused", 10).await;
    let json = site.manifest("0.2.0");
    let good = sign(&site.key, 5, &json);
    let mut changed = good.clone();
    let middle = changed.len() / 2;
    changed[middle] ^= 1;
    let patches = site.key.sign(Kind::Patches, 5, json.as_bytes()).unwrap();

    type Expected = fn(&Error) -> bool;
    let cases: [(&str, Vec<u8>, Expected); 8] = [
        ("wrong kind", patches, |e| {
            matches!(e, Error::Refused(Refusal::WrongKind { .. }))
        }),
        ("wrong key", sign(&test_key(), 5, &json), |e| {
            matches!(e, Error::Refused(Refusal::UnknownKey(_)))
        }),
        ("changed", changed, |e| {
            matches!(e, Error::Refused(Refusal::BadSignature))
        }),
        ("cut", good[..good.len() - 1].to_vec(), |e| {
            matches!(e, Error::Refused(Refusal::CutShort))
        }),
        ("a page", b"<html>".to_vec(), |e| {
            matches!(e, Error::Refused(Refusal::NotSigned))
        }),
        ("not signed", json.into_bytes(), |e| {
            matches!(e, Error::Refused(Refusal::NotSigned))
        }),
        ("too large", vec![b'x'; MAX_LEN + 1], |e| {
            matches!(e, Error::TooLarge)
        }),
        ("older", sign(&site.key, 0, "{}"), |e| {
            matches!(e, Error::Refused(Refusal::OldSerial { serial: 0, min: 1 }))
        }),
    ];
    let app = site.app();
    available(app.check().await);
    let before = fs::read(site.folder.file("seen.json")).unwrap();
    for (name, bytes, expected) in cases {
        site.serves(bytes);
        let error = app.check().await.expect_err(name);
        assert!(expected(&error), "{name}: {error:?}");
        assert!(!error.to_string().is_empty());
        let after = fs::read(site.folder.file("seen.json")).unwrap();
        assert_eq!(after, before, "{name}");
    }
    // Without a word on its length.
    site.server.add_stream(support::MANIFEST, 2 * MAX_LEN);
    assert!(matches!(app.check().await, Err(Error::TooLarge)));
    site.server.expire(support::MANIFEST);
    assert!(matches!(app.check().await, Err(Error::Net(e)) if e.status().is_some()));

    site.serves(good);
    available(app.check().await);
}

#[tokio::test]
async fn an_old_manifest_can_not_be_played_back() {
    let site = Site::new("playback", 10).await;
    let is_old = |result| {
        matches!(
            result,
            Err(Error::Refused(Refusal::OldSerial { serial: 4, min: 5 }))
        )
    };
    let running = site.app();
    site.publishes(5, "0.3.0");
    available(running.check().await);
    // Older, and yet it speaks of a higher version.
    site.publishes(4, "0.4.0");
    assert!(is_old(running.check().await));
    assert!(is_old(site.app().check().await));

    // The number is known without the manifest, and without the note.
    let (kept, note) = (
        site.folder.file("manifest.signed"),
        site.folder.file("seen.json"),
    );
    let manifest = fs::read(&kept).unwrap();
    fs::remove_file(&kept).unwrap();
    assert!(is_old(site.app().check().await));
    fs::write(&kept, manifest).unwrap();
    for damaged in ["", "{", "[]", r#"{"seen": 5}"#] {
        fs::write(&note, damaged).unwrap();
        assert!(is_old(site.app().check().await), "{damaged}");
    }
    // And, while the app runs, without either.
    fs::remove_dir_all(&site.folder.0).unwrap();
    assert!(is_old(running.check().await));
}

#[tokio::test]
async fn the_number_counts_even_if_the_rest_can_not_be_read() {
    let site = Site::new("unreadable", 10).await;
    available(site.app().check().await);
    // As a later version of the manifest might look.
    site.publishes_json(9, r#"{"format": 2}"#);
    assert!(matches!(site.app().check().await, Err(Error::Manifest(_))));
    site.publishes(8, "0.2.0");
    let error = site.app().check().await.unwrap_err();
    let old = Refusal::OldSerial { serial: 8, min: 9 };
    assert!(matches!(error, Error::Refused(e) if e == old));
    site.publishes(9, "0.2.0");
    available(site.app().check().await);
}

#[tokio::test]
async fn a_key_is_replaced_and_its_numbers_go_with_it() {
    let site = Site::new("keys", 10).await;
    // Somebody stole the key and used up all numbers.
    site.publishes(u64::MAX, "9.0.0");
    available(site.app().check().await);

    let new = test_key();
    site.serves(sign(&new, 2, &site.manifest("0.2.0")));
    let mut config = site.config();
    config.keys.push(new.public());
    let both = Updates::new(config.clone());
    assert!(both.check().await.is_err(), "while the old key is trusted");
    config.keys = vec![new.public()];
    available(Updates::new(config).check().await);
}

#[tokio::test]
async fn without_a_key_or_a_source_nothing_is_asked() {
    let site = Site::new("off", 10).await;
    let (mut no_key, mut no_source) = (site.config(), site.config());
    no_key.keys.clear();
    no_source.sources.clear();
    for config in [no_key, no_source] {
        let app = Updates::new(config);
        assert_eq!(app.check().await.unwrap(), Check::Off);
        assert_eq!(app.ready().await.unwrap(), None);
        app.clean().await.unwrap();
    }
    let log = site.server.state.request_log.lock().unwrap().clone();
    assert_eq!(log, [], "no request");
    assert!(!site.folder.0.exists(), "and nothing on the disk");

    // A file from when there was a key is not given out, and cleaned up.
    site.download().await.unwrap();
    let mut config = site.config();
    config.keys.clear();
    let app = Updates::new(config);
    assert_eq!(app.ready().await.unwrap(), None);
    app.clean().await.unwrap();
    assert_eq!(site.folder.names(), ["manifest.signed", "seen.json"]);
}

#[tokio::test]
async fn the_next_source_is_asked_if_one_has_nothing_usable() {
    let site = Site::new("sources", 10).await;
    let nowhere = Url::parse("http://127.0.0.1:1/update.signed").unwrap();
    let mut config = site.config();
    config.sources = vec![nowhere.clone(), site.url()];
    available(Updates::new(config.clone()).check().await);

    config.sources = vec![site.url(), nowhere];
    let app = Updates::new(config);
    available(app.check().await);
    site.publishes(0, "0.2.0");
    let error = app.check().await.unwrap_err();
    assert!(matches!(error, Error::Refused(_)), "the first: {error:?}");
}

#[tokio::test]
async fn a_source_that_keeps_quiet_is_given_up() {
    let site = Site::new("quiet", 10).await;
    let state = &site.server.state;
    state
        .header_delay_ms
        .store(60_000, std::sync::atomic::Ordering::SeqCst);
    let mut config = site.config();
    config.timeout = Duration::from_millis(200);
    let error = Updates::new(config).check().await.unwrap_err();
    assert!(matches!(error, Error::TimedOut(_)), "{error:?}");
}

#[tokio::test]
async fn nothing_is_taken_over_plain_http() {
    let site = Site::new("http", 10).await;
    // This machine under a name: plain http, and not a loopback address.
    let named = |path: &str| {
        let link = site.server.url_for(path).to_string();
        link.replace("127.0.0.1", "localhost") + "?token=hunter2"
    };
    let is_insecure = |result: Result<Check, Error>| {
        let error = result.unwrap_err();
        assert!(matches!(error, Error::Insecure(_)), "{error:?}");
        assert!(!format!("{error} {error:?}").contains("hunter2"));
    };
    let mut config = site.config();
    config.sources = vec![named(support::MANIFEST).parse().unwrap()];
    is_insecure(Updates::new(config).check().await);
    assert!(site.server.state.request_log.lock().unwrap().is_empty());

    // Sent there by a redirect.
    let other = serve(ServerConfig::new(1)).await;
    let mut config = site.config();
    config.sources = vec![other.redirect("/r", &named(support::MANIFEST))];
    is_insecure(Updates::new(config).check().await);
    assert!(!site.folder.0.exists());

    // A redirect within the rules.
    let mut config = site.config();
    config.sources = vec![other.redirect("/r", site.url().as_str())];
    available(Updates::new(config).check().await);

    // The file itself.
    let json = site.manifest_for("0.2.0", &named(FILE).parse().unwrap(), &site.file);
    site.publishes_json(2, &json);
    assert!(matches!(site.app().check().await, Err(Error::Manifest(_))));
}

#[tokio::test]
async fn debug_output_shows_no_secrets() {
    let site = Site::new("debug", 10).await;
    let mut config = site.config();
    config.sources = vec![
        "https://me:pw77@files.example/m?token=hunter2"
            .parse()
            .unwrap(),
    ];
    let url = site.server.url_for(&format!("{FILE}?token=hunter2"));
    site.publishes_json(1, &site.manifest_for("0.2.0", &url, &site.file));
    let text = format!(
        "{config:?} {:?} {:?}",
        Updates::new(config.clone()),
        site.release().await
    );
    assert!(text.contains("https://files.example/m"), "{text}");
    assert!(text.contains(FILE), "{text}");
    assert!(
        !text.contains("hunter2") && !text.contains("pw77"),
        "{text}"
    );
}

const FOLDER: &str = "ALLMEDIA_UPDATE_TEST_FOLDER";
const SOURCE: &str = "ALLMEDIA_UPDATE_TEST_SOURCE";
const KEY: &str = "ALLMEDIA_UPDATE_TEST_KEY";

/// Not a test of its own: the other process of the tests below, which run
/// this one with the three variables set.
#[tokio::test]
async fn check_as_another_process() {
    let (Ok(folder), Ok(source), Ok(key)) = (env::var(FOLDER), env::var(SOURCE), env::var(KEY))
    else {
        return;
    };
    let mut config = config(folder.as_ref(), &source.parse().unwrap(), &test_key());
    config.keys = vec![key.parse().unwrap()];
    match Updates::new(config).check().await {
        Ok(Check::Available(release)) => println!("got {}", release.version()),
        other => println!("got {other:?}"),
    }
}

fn another_process(site: &Site, source: &Url) -> Command {
    let mut other = Command::new(env::current_exe().unwrap());
    other
        .args(["--exact", "check_as_another_process", "--nocapture"])
        .env(FOLDER, &site.folder.0)
        .env(SOURCE, source.as_str())
        .env(KEY, site.key.public().to_string());
    other
}

async fn said(mut other: Command) -> String {
    let run = tokio::task::spawn_blocking(move || other.output());
    let output = run.await.unwrap().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_manifest_is_refused_in_a_second_process_too() {
    let site = Site::new("second", 10).await;
    site.publishes(5, "0.2.0");
    let first = said(another_process(&site, &site.url())).await;
    assert!(first.contains("got 0.2.0"), "{first}");
    site.publishes(4, "0.3.0");
    let second = said(another_process(&site, &site.url())).await;
    assert!(
        second.contains("OldSerial { serial: 4, min: 5 }"),
        "{second}"
    );
    assert!(site.app().check().await.is_err());
}

/// Two processes, and two parts of one process, that get an older and a newer
/// manifest at the same moment. Whoever is last, the newer one stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_highest_number_stays_when_two_check_at_once() {
    let site = Site::new("race", 10).await;
    let older = serve(ServerConfig::new(1)).await;
    let source = older.url_for(support::MANIFEST);
    let publish = |serial: u64| {
        let json = site.manifest("0.2.0");
        older.add_body(support::MANIFEST, sign(&site.key, serial, &json), "\"o\"");
        site.publishes(serial + 1, "0.3.0");
    };
    let check_kept = async |highest: u64| {
        let note = fs::read_to_string(site.folder.file("seen.json")).unwrap();
        assert!(note.contains(&format!(":{highest}}}")), "{highest}: {note}");
        let kept = fs::read(site.folder.file("manifest.signed")).unwrap();
        let keys = [site.key.public()];
        assert!(allmedia_signed::verify(&kept, Kind::Update, &keys, highest).is_ok());
        assert_eq!(site.folder.names().len(), 2, "nothing left over");
    };
    for round in 1..=10 {
        publish(10 * round);
        let both = tokio::join!(
            said(another_process(&site, &source)),
            said(another_process(&site, &site.url()))
        );
        assert!(both.1.contains("got 0.3.0"), "{both:?}");
        check_kept(10 * round + 1).await;
    }
    for round in 11..=60 {
        publish(10 * round);
        let start = |source: &Url, key: &SigningKey| {
            let app = Updates::new(config(&site.folder.0, source, key));
            tokio::spawn(async move { app.check().await })
        };
        let (old, new) = (start(&source, &site.key), start(&site.url(), &site.key));
        match old.await.unwrap() {
            Ok(_) | Err(Error::Refused(Refusal::OldSerial { .. })) => {}
            Err(e) => panic!("{e}"),
        }
        available(new.await.unwrap());
        check_kept(10 * round + 1).await;
    }
}

#[tokio::test]
async fn a_folder_that_can_not_be_written_is_reported() {
    let site = Site::new("no-folder", 10).await;
    fs::write(&site.folder.0, "a file where the folder should be").unwrap();
    let error = site.app().check().await.unwrap_err();
    assert!(matches!(error, Error::Folder { .. }), "{error:?}");
    fs::remove_file(&site.folder.0).unwrap();
}
