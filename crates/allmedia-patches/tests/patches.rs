//! Fetching, checking and caching, against a local server.

#![allow(clippy::unwrap_used, unreachable_pub)]

mod support;

use std::{
    collections::BTreeSet,
    env, fs,
    process::Command,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use allmedia_extract::ExtractCx;
use allmedia_net::Url;
use allmedia_patches::{Error, Look, Patches, Refresh, Refusal};
use allmedia_signed::{Kind, MAX_LEN};
use support::{Answer, Folder, Site, config, doc_id, sign, signed, start, test_key};
use tokio::sync::Barrier;

fn nowhere() -> Url {
    Url::parse("http://127.0.0.1:1/patches.signed").unwrap()
}

#[tokio::test]
async fn a_new_file_is_used_and_survives_a_restart_without_network() {
    let (key, folder) = (test_key(), Folder::new("restart"));
    let site = Site::new(Answer::File(signed(&key, 1, "one"), None)).await;

    let patches = start(&site.url, &folder, &[&key]);
    assert_eq!(patches.load_cached().unwrap(), None);
    assert_eq!(
        (doc_id(&patches).as_str(), patches.serial()),
        ("the default", None)
    );
    assert!(
        !folder.0.exists(),
        "nothing is written before there is a file"
    );

    let Refresh::New(file) = patches.refresh().await.unwrap() else {
        panic!("nothing new");
    };
    let values = file.payload().patches();
    assert_eq!(values.str("instagram", "doc_id", ""), "one");
    assert!(Arc::ptr_eq(values, &patches.values()));
    assert_eq!(patches.serial(), Some(1));
    assert_eq!(patches.refresh().await.unwrap(), Refresh::NothingNew);

    let restarted = start(&nowhere(), &folder, &[&key]);
    assert_eq!(restarted.load_cached().unwrap(), Some(file));
    assert_eq!(
        (doc_id(&restarted).as_str(), restarted.serial()),
        ("one", Some(1))
    );
    assert!(matches!(restarted.refresh().await, Err(Error::Net(_))));
    assert_eq!(doc_id(&restarted), "one");
}

/// The way an extractor meets it.
#[tokio::test]
async fn an_extractor_reads_the_new_value_after_a_refresh() {
    let (key, folder) = (test_key(), Folder::new("extractor"));
    let file = |serial, base: &str| {
        let payload = format!(r#"{{"patches": {{"gitlab": {{"api_base": "{base}"}}}}}}"#);
        sign(&key, serial, &payload)
    };
    let site = Site::new(Answer::File(file(1, "https://one.example"), None)).await;
    let config = config(Some(&site.url), &folder, &[&key]);
    let net = config.net.clone();
    let patches = Patches::new(config);
    let read = || {
        let cx = ExtractCx::new(net.clone()).with_patches(patches.values());
        let base = cx
            .patches()
            .str("gitlab", "api_base", "https://default.example");
        base.to_owned()
    };
    assert_eq!(read(), "https://default.example");
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(read(), "https://one.example");
    site.publishes(&file(2, "https://two.example"));
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(read(), "https://two.example");
    // Taken back, so the default counts again.
    site.publishes(&sign(&key, 3, r#"{"patches": {}}"#));
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(read(), "https://default.example");
}

#[tokio::test]
async fn whatever_goes_wrong_leaves_the_values_and_the_cache_alone() {
    let (key, stranger) = (test_key(), test_key());
    let folder = Folder::new("failures");
    let site = Site::new(Answer::File(signed(&key, 5, "five"), Some("\"v5\""))).await;
    let mut config = config(Some(&site.url), &folder, &[&key]);
    config.timeout = Duration::from_millis(500);
    let patches = Patches::new(config);
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    let before = folder.content();

    // The same port under a name: plain http, and not a loopback address.
    let elsewhere = Site::new(Answer::File(signed(&key, 9, "elsewhere"), None)).await;
    let insecure = elsewhere.url.as_str().replace("127.0.0.1", "localhost");

    let new = signed(&key, 6, "six");
    let mut damaged = new.clone();
    let middle = damaged.len() / 2;
    damaged[middle] ^= 1;
    let update = key.sign(Kind::Update, 6, b"{\"patches\": {}}").unwrap();

    type Expected = fn(&Error) -> bool;
    let cases: Vec<(&str, Answer, Expected)> = vec![
        ("older", Answer::File(signed(&key, 4, "four"), None), |e| {
            matches!(e, Error::Refused(Refusal::OldSerial { serial: 4, min: 5 }))
        }),
        ("damaged", Answer::File(damaged, None), |e| {
            matches!(e, Error::Refused(Refusal::BadSignature))
        }),
        (
            "cut",
            Answer::File(new[..new.len() - 1].to_vec(), None),
            |e| matches!(e, Error::Refused(Refusal::CutShort)),
        ),
        (
            "stranger",
            Answer::File(signed(&stranger, 6, "x"), None),
            |e| matches!(e, Error::Refused(Refusal::UnknownKey(_))),
        ),
        ("other kind", Answer::File(update, None), |e| {
            matches!(e, Error::Refused(Refusal::WrongKind { .. }))
        }),
        ("a page", Answer::File(b"<html>".to_vec(), None), |e| {
            matches!(e, Error::Refused(Refusal::NotSigned))
        }),
        (
            "403",
            Answer::Status("403 Forbidden"),
            |e| matches!(e, Error::Net(e) if e.status().is_some_and(|s| s == 403)),
        ),
        (
            "503",
            Answer::Status("503 Service Unavailable"),
            |e| matches!(e, Error::Net(e) if e.status().is_some_and(|s| s == 503)),
        ),
        (
            "503 with a time",
            Answer::Busy("7200"),
            |e| matches!(e, Error::NotNow { after, .. } if after.as_secs() == 7200),
        ),
        ("silence", Answer::Silence, |e| {
            matches!(e, Error::TimedOut(_))
        }),
        ("trickle", Answer::Trickle, |e| {
            matches!(e, Error::TimedOut(_))
        }),
        ("huge", Answer::Announce(MAX_LEN + 1), |e| {
            matches!(e, Error::TooLarge)
        }),
        ("endless", Answer::Endless, |e| matches!(e, Error::TooLarge)),
        (
            "to http",
            Answer::Redirect(insecure),
            |e| matches!(e, Error::Insecure(link) if link.starts_with("http://localhost:")),
        ),
    ];
    for (name, answer, expected) in cases {
        site.answers(answer);
        let error = patches.refresh().await.expect_err(name);
        assert!(expected(&error), "{name}: {error:?}");
        assert!(!error.to_string().is_empty());
        assert_eq!(
            (doc_id(&patches).as_str(), patches.serial()),
            ("five", Some(5)),
            "{name}"
        );
        assert_eq!(folder.content(), before, "{name}");
    }
    assert_eq!(elsewhere.asked().len(), 1, "the redirect was followed");

    let restarted = start(&nowhere(), &folder, &[&key]);
    restarted.load_cached().unwrap();
    assert_eq!(doc_id(&restarted), "five");
    site.publishes(&new);
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(doc_id(&patches), "six");
}

/// Of the two kinds of files, there may be only one.
#[tokio::test]
async fn a_file_that_is_not_there_is_no_error() {
    let (key, folder) = (test_key(), Folder::new("not-there"));
    let site = Site::new(Answer::Status("404 Not Found")).await;
    let patches = start(&site.url, &folder, &[&key]);
    assert_eq!(patches.refresh().await.unwrap(), Refresh::NotPublished);
    assert!(!folder.0.exists());

    site.answers(Answer::File(signed(&key, 1, "one"), Some("\"v1\"")));
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    let before = folder.content();
    for gone in ["404 Not Found", "410 Gone"] {
        site.answers(Answer::Status(gone));
        assert_eq!(patches.refresh().await.unwrap(), Refresh::NotPublished);
        assert_eq!(doc_id(&patches), "one", "{gone}");
        assert_eq!(folder.content(), before, "{gone}");
    }
    let restarted = start(&nowhere(), &folder, &[&key]);
    restarted.load_cached().unwrap();
    assert_eq!(doc_id(&restarted), "one");
}

#[tokio::test]
async fn a_redirect_within_the_rules_is_followed() {
    let (key, folder) = (test_key(), Folder::new("redirect"));
    let files = Site::new(Answer::File(signed(&key, 1, "one"), None)).await;
    let site = Site::new(Answer::Redirect(files.url.to_string())).await;
    let patches = start(&site.url, &folder, &[&key]);
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
}

#[tokio::test]
async fn without_a_key_or_a_source_nothing_happens() {
    let (key, folder) = (test_key(), Folder::new("off"));
    let site = Site::new(Answer::File(signed(&key, 1, "one"), None)).await;
    // There is a file in the cache, from when there was a key.
    assert!(start(&site.url, &folder, &[&key]).refresh().await.is_ok());
    let before = folder.content();
    site.asked();

    let no_key = start(&site.url, &folder, &[]);
    assert_eq!(no_key.load_cached().unwrap(), None);
    assert_eq!(no_key.refresh().await.unwrap(), Refresh::Off);
    assert_eq!(doc_id(&no_key), "the default");
    let no_source = Patches::new(config(None, &folder, &[&key]));
    assert_eq!(no_source.refresh().await.unwrap(), Refresh::Off);
    assert_eq!(site.asked(), [], "no request");
    assert_eq!(folder.content(), before);
}

#[tokio::test]
async fn an_insecure_source_is_not_asked() {
    let (key, folder) = (test_key(), Folder::new("insecure"));
    let site = Site::new(Answer::File(signed(&key, 1, "one"), None)).await;
    let link = site.url.as_str().replace("127.0.0.1", "localhost") + "?token=hunter2";
    let patches = start(&Url::parse(&link).unwrap(), &folder, &[&key]);
    let error = patches.refresh().await.unwrap_err();
    assert!(matches!(error, Error::Insecure(_)), "{error:?}");
    assert!(!format!("{error} {error:?}").contains("hunter2"));
    assert_eq!(site.asked(), []);
}

#[tokio::test]
async fn the_etag_saves_the_second_fetch() {
    let (key, folder) = (test_key(), Folder::new("etag"));
    let site = Site::new(Answer::File(signed(&key, 1, "one"), Some("\"v1\""))).await;
    let v1 = Some("\"v1\"".to_owned());

    let patches = start(&site.url, &folder, &[&key]);
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(patches.refresh().await.unwrap(), Refresh::NothingNew);
    assert_eq!(site.asked(), [None, v1.clone()]);

    // Also after a restart, with or without a look at the cache first.
    let restarted = start(&site.url, &folder, &[&key]);
    restarted.load_cached().unwrap();
    assert_eq!(restarted.refresh().await.unwrap(), Refresh::NothingNew);
    let hasty = start(&site.url, &folder, &[&key]);
    assert!(matches!(hasty.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(doc_id(&hasty), "one");
    assert_eq!(site.asked(), [v1.clone(), v1.clone()]);

    site.answers(Answer::File(signed(&key, 2, "two"), Some("\"v2\"")));
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(doc_id(&patches), "two");
    assert_eq!(site.asked(), [v1]);

    // An ETag of one server is not told to another.
    let other = Site::new(Answer::File(signed(&key, 2, "two"), Some("\"v2\""))).await;
    let moved = start(&other.url, &folder, &[&key]);
    moved.load_cached().unwrap();
    assert_eq!(moved.refresh().await.unwrap(), Refresh::NothingNew);
    assert_eq!(other.asked(), [None]);
}

#[tokio::test]
async fn a_damaged_cache_is_ignored_and_repaired() {
    let (key, stranger) = (test_key(), test_key());
    let folder = Folder::new("damaged");
    let good = signed(&key, 5, "five");
    let site = Site::new(Answer::File(good.clone(), Some("\"v5\""))).await;
    assert!(start(&site.url, &folder, &[&key]).refresh().await.is_ok());

    let mut flipped = good.clone();
    flipped[60] ^= 1;
    for (name, bad) in [
        ("empty", Vec::new()),
        ("flipped", flipped),
        ("cut", good[..50].to_vec()),
        ("huge", vec![b'x'; 2 * MAX_LEN]),
        ("by a stranger", signed(&stranger, 9, "nine")),
        ("an old one", signed(&key, 4, "four")),
    ] {
        fs::write(folder.signed(), bad).unwrap();
        let patches = start(&site.url, &folder, &[&key]);
        let error = patches.load_cached().expect_err(name);
        assert!(matches!(error, Error::Refused(_)), "{name}: {error:?}");
        assert_eq!(doc_id(&patches), "the default", "{name}");

        site.asked();
        assert!(
            matches!(patches.refresh().await, Ok(Refresh::New(_))),
            "{name}"
        );
        assert_eq!(site.asked(), [None], "{name}: the whole file, not a 304");
        assert_eq!(doc_id(&patches), "five", "{name}");
        assert_eq!(fs::read(folder.signed()).unwrap(), good, "{name}");
    }

    // The same while the app runs.
    let patches = start(&site.url, &folder, &[&key]);
    patches.load_cached().unwrap();
    fs::remove_file(folder.signed()).unwrap();
    assert_eq!(patches.refresh().await.unwrap(), Refresh::NothingNew);
    assert_eq!(fs::read(folder.signed()).unwrap(), good);
}

#[tokio::test]
async fn an_old_file_can_not_be_played_back() {
    let (key, folder) = (test_key(), Folder::new("playback"));
    let site = Site::new(Answer::File(signed(&key, 5, "five"), None)).await;
    let refresh = async || start(&site.url, &folder, &[&key]).refresh().await;
    let is_old = |result| {
        matches!(
            result,
            Err(Error::Refused(Refusal::OldSerial { min: 5, .. }))
        )
    };
    assert!(refresh().await.is_ok());

    site.publishes(&signed(&key, 4, "four"));
    assert!(is_old(refresh().await));
    // The number is known without the file, and without the note.
    let signed_file = fs::read(folder.signed()).unwrap();
    fs::remove_file(folder.signed()).unwrap();
    assert!(is_old(refresh().await));
    fs::write(folder.signed(), signed_file).unwrap();
    for note in ["", "{", "[]", r#"{"seen": 5}"#] {
        fs::write(folder.note(), note).unwrap();
        assert!(is_old(refresh().await), "{note}");
    }
    fs::remove_file(folder.note()).unwrap();
    assert!(is_old(refresh().await));
}

#[tokio::test]
async fn a_file_for_other_versions_is_left_alone_but_counted() {
    let (key, folder) = (test_key(), Folder::new("versions"));
    let site = Site::new(Answer::File(signed(&key, 1, "one"), Some("\"v1\""))).await;
    let patches = start(&site.url, &folder, &[&key]);
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));

    let newer = r#"{"app": {"from": "0.4.0"}, "patches": {"instagram": {"doc_id": "newer"}}}"#;
    let newer = sign(&key, 3, newer);
    site.answers(Answer::File(newer.clone(), Some("\"v3\"")));
    let other = Refresh::NotForThisVersion { serial: 3 };
    assert_eq!(patches.refresh().await.unwrap(), other);
    assert_eq!(
        (doc_id(&patches).as_str(), patches.serial()),
        ("one", Some(1))
    );

    // Number 3 was seen, so number 2 is old. What is in use still loads.
    site.publishes(&signed(&key, 2, "two"));
    let error = patches.refresh().await.unwrap_err();
    assert!(matches!(
        error,
        Error::Refused(Refusal::OldSerial { serial: 2, min: 3 })
    ));
    let restarted = start(&site.url, &folder, &[&key]);
    restarted.load_cached().unwrap();
    assert_eq!(doc_id(&restarted), "one");

    // The app is updated and gets it, also from a server with ETags.
    site.answers(Answer::File(newer, Some("\"v3\"")));
    let mut config = config(Some(&site.url), &folder, &[&key]);
    config.app_version = "0.4.0".parse().unwrap();
    let updated = Patches::new(config);
    updated.load_cached().unwrap();
    assert!(matches!(updated.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(doc_id(&updated), "newer");

    // Back to the old version: the cached file is not for it, and no 304 may
    // hide that.
    let back = start(&site.url, &folder, &[&key]);
    assert_eq!(back.load_cached().unwrap(), None);
    site.asked();
    assert_eq!(back.refresh().await.unwrap(), other);
    assert_eq!(site.asked(), [None]);
    assert_eq!(doc_id(&back), "the default");
}

/// As a later version of the file might look.
#[tokio::test]
async fn the_number_counts_even_if_the_rest_can_not_be_read() {
    let (key, folder) = (test_key(), Folder::new("unreadable"));
    let site = Site::new(Answer::File(signed(&key, 5, "five"), Some("\"v5\""))).await;
    let patches = start(&site.url, &folder, &[&key]);
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    let in_use = || (doc_id(&patches), patches.serial());
    let five = ("five".to_owned(), Some(5));

    site.publishes(&sign(&key, 9, r#"{"patches": {}, "only_on": "macos"}"#));
    let error = patches.refresh().await.unwrap_err();
    assert!(matches!(error, Error::Payload(_)), "{error:?}");
    assert!(error.to_string().contains("only_on"), "{error}");
    assert_eq!(in_use(), five);

    site.publishes(&signed(&key, 7, "seven"));
    let is_old = |result| {
        let old = Refusal::OldSerial { serial: 7, min: 9 };
        matches!(result, Err(Error::Refused(e)) if e == old)
    };
    assert!(is_old(patches.refresh().await));
    assert_eq!(in_use(), five);
    // After a restart as well, where the file in use still loads.
    let restarted = start(&site.url, &folder, &[&key]);
    restarted.load_cached().unwrap();
    assert_eq!(doc_id(&restarted), "five");
    assert!(is_old(restarted.refresh().await));
    // And while the app runs, without a word of it on the disk.
    fs::remove_dir_all(&folder.0).unwrap();
    assert!(is_old(patches.refresh().await));

    site.publishes(&signed(&key, 9, "nine"));
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(doc_id(&patches), "nine");
}

#[tokio::test]
async fn a_key_is_replaced_and_its_numbers_go_with_it() {
    let (old, new) = (test_key(), test_key());
    let folder = Folder::new("keys");
    // Somebody stole the old key and used up all numbers.
    let site = Site::new(Answer::File(signed(&old, u64::MAX, "stolen"), None)).await;
    assert!(start(&site.url, &folder, &[&old]).refresh().await.is_ok());

    site.publishes(&signed(&new, 8, "eight"));
    let both = start(&site.url, &folder, &[&old, &new]);
    assert!(
        both.refresh().await.is_err(),
        "while the old key is trusted"
    );

    let replaced = start(&site.url, &folder, &[&new]);
    let error = replaced.load_cached().unwrap_err();
    assert!(matches!(error, Error::Refused(Refusal::UnknownKey(_))));
    assert!(matches!(replaced.refresh().await, Ok(Refresh::New(_))));
    let restarted = start(&nowhere(), &folder, &[&new]);
    restarted.load_cached().unwrap();
    assert_eq!(doc_id(&restarted), "eight");
}

/// The process may end between the two files.
#[tokio::test]
async fn a_new_file_with_an_old_note_is_fine() {
    let (key, folder) = (test_key(), Folder::new("between"));
    let site = Site::new(Answer::File(signed(&key, 1, "one"), Some("\"v1\""))).await;
    assert!(start(&site.url, &folder, &[&key]).refresh().await.is_ok());
    let two = signed(&key, 2, "two");
    fs::write(folder.signed(), &two).unwrap();

    let patches = start(&site.url, &folder, &[&key]);
    patches.load_cached().unwrap();
    assert_eq!(doc_id(&patches), "two");
    site.asked();
    site.answers(Answer::File(two, Some("\"v2\"")));
    assert_eq!(patches.refresh().await.unwrap(), Refresh::NothingNew);
    assert_eq!(site.asked(), [None], "the ETag is of the file before");
    site.publishes(&signed(&key, 1, "one"));
    assert!(patches.refresh().await.is_err());
}

#[tokio::test]
async fn a_cache_that_can_not_be_written_is_reported() {
    let (key, folder) = (test_key(), Folder::new("unwritable"));
    fs::write(&folder.0, "a file where the folder should be").unwrap();
    let site = Site::new(Answer::File(signed(&key, 1, "one"), None)).await;
    let patches = start(&site.url, &folder, &[&key]);
    let error = patches.refresh().await.unwrap_err();
    assert!(matches!(error, Error::Cache { .. }), "{error:?}");
    assert_eq!(doc_id(&patches), "the default");
    fs::remove_file(&folder.0).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn refreshes_at_the_same_time_take_turns() {
    let (key, folder) = (test_key(), Folder::new("turns"));
    let site = Site::new(Answer::File(signed(&key, 1, "one"), Some("\"v1\""))).await;
    let patches = start(&site.url, &folder, &[&key]);
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let patches = patches.clone();
            tokio::spawn(async move { patches.refresh().await.unwrap() })
        })
        .collect();
    let mut new = 0;
    for task in tasks {
        new += usize::from(matches!(task.await.unwrap(), Refresh::New(_)));
    }
    assert_eq!(new, 1);
    let names: Vec<_> = folder.content().into_iter().map(|(path, _)| path).collect();
    assert_eq!(names, [folder.note(), folder.signed()], "nothing left over");
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn look(at: SystemTime, failures: u32, leave_alone: Duration) -> Look {
    Look {
        at,
        is_over: true,
        failures,
        leave_alone,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_cache_is_for_its_owner_only_and_not_behind_a_link() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (key, folder) = (test_key(), Folder::new("owner"));
    let site = Site::new(Answer::File(signed(&key, 1, "one"), None)).await;
    let patches = start(&site.url, &folder, &[&key]);
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(folder.0.clone()), 0o700);
    for name in ["patches.signed", "patches.seen.json", "patches.lock"] {
        assert_eq!(mode(folder.0.join(name)), 0o600, "{name}");
    }

    let other = Folder::new("owner-other");
    fs::create_dir(&other.0).unwrap();
    fs::remove_dir_all(&folder.0).unwrap();
    symlink(&other.0, &folder.0).unwrap();
    let refreshed = start(&site.url, &folder, &[&key]).refresh().await;
    fs::remove_file(&folder.0).unwrap();
    assert!(matches!(refreshed, Err(Error::Cache { .. })));
    assert_eq!(fs::read_dir(&other.0).unwrap().count(), 0);
}

/// A command of a second often ends while the cache is being written.
#[tokio::test]
async fn what_a_program_has_left_half_written_is_cleared() {
    let (key, folder) = (test_key(), Folder::new("left-behind"));
    let patches = start(&nowhere(), &folder, &[&key]);
    patches
        .keep_look(look(UNIX_EPOCH + DAY, 0, Duration::ZERO))
        .await
        .unwrap();
    let written = folder.content();
    let half = |name: &str| fs::write(folder.0.join(name), "{").unwrap();
    half("patches.1-0.new");
    half("patches.seen.1-1.new");
    half("patches.signed.1-2.new");
    half("patches.seen.json.1-3.new");
    patches
        .keep_look(look(UNIX_EPOCH + DAY, 0, Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(folder.content(), written);

    // The lock on the other kind is another one, so somebody may be writing.
    half("scripts.1-0.new");
    patches
        .keep_look(look(UNIX_EPOCH + DAY, 0, Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(folder.content().len(), written.len() + 1);
}

#[tokio::test]
async fn the_last_look_is_known_after_a_restart() {
    let (key, folder) = (test_key(), Folder::new("look"));
    let site = Site::new(Answer::Busy("86400")).await;
    let patches = start(&site.url, &folder, &[&key]);
    assert_eq!(patches.last_look().await, None);
    let at = UNIX_EPOCH + 20_000 * DAY;
    let first = look(at, 2, DAY);
    patches.keep_look(first).await.unwrap();
    // The query of a link is not kept, and makes no other source of it.
    let mut same = site.url.clone();
    same.set_query(Some("token=hunter2"));
    let restarted = start(&same, &folder, &[&key]);
    assert_eq!(restarted.last_look().await, Some(first));

    // What another program was told in the meantime is not forgotten.
    let later = look(at + DAY / 4, 0, Duration::ZERO);
    let kept = Look {
        leave_alone: DAY * 3 / 4,
        ..later
    };
    assert_eq!(restarted.keep_look(later).await.unwrap(), kept);
    assert_eq!(patches.last_look().await, Some(kept));
    let (path, text) = folder.content().pop().unwrap();
    assert!(path.ends_with("patches.looked.json"), "{path:?}");
    assert!(!String::from_utf8(text).unwrap().contains("hunter2"));

    // Another server has said nothing yet.
    let moved = start(&nowhere(), &folder, &[&key]);
    assert_eq!(moved.last_look().await, None);
    moved.keep_look(later).await.unwrap();
    assert_eq!(moved.last_look().await, Some(later));
    assert_eq!(patches.last_look().await, None);

    for damaged in ["", "{", "[]", r#"{"at": 5}"#, r#"{"at": -1}"#] {
        fs::write(&path, damaged).unwrap();
        assert_eq!(patches.last_look().await, None, "{damaged}");
    }
    patches.keep_look(first).await.unwrap();
    assert_eq!(patches.last_look().await, Some(first));

    let no_source = Patches::new(config(None, &folder, &[&key]));
    no_source.keep_look(later).await.unwrap();
    assert_eq!(no_source.last_look().await, None);
    assert_eq!(patches.last_look().await, Some(first));
    assert_eq!(site.asked(), [], "none of this asks the server");
}

const FOLDER: &str = "ALLMEDIA_PATCHES_TEST_FOLDER";
const SOURCE: &str = "ALLMEDIA_PATCHES_TEST_SOURCE";
const KEY: &str = "ALLMEDIA_PATCHES_TEST_KEY";

/// Not a test of its own: the other process of the next one, which runs this
/// one with the three variables set.
#[tokio::test]
async fn refresh_as_another_process() {
    let (Ok(folder), Ok(source), Ok(key)) = (env::var(FOLDER), env::var(SOURCE), env::var(KEY))
    else {
        return;
    };
    let unused = Folder::new("unused");
    let mut config = config(Some(&source.parse().unwrap()), &unused, &[]);
    config.folder = folder.into();
    config.keys = vec![key.parse().unwrap()];
    let patches = Patches::new(config);
    match patches.refresh().await {
        Ok(Refresh::New(file)) => println!("uses {}", file.serial()),
        other => println!("got {other:?}"),
    }
}

const ROUNDS: &str = "ALLMEDIA_PATCHES_TEST_ROUNDS";

/// Not a test of its own: one of the other processes of the next one. The time
/// of each look it keeps tells the number that belongs to it.
#[tokio::test]
async fn keep_looks_as_another_process() {
    let (Ok(folder), Ok(rounds)) = (env::var(FOLDER), env::var(ROUNDS)) else {
        return;
    };
    let unused = Folder::new("unused-look");
    let mut config = config(Some(&nowhere()), &unused, &[]);
    config.folder = folder.into();
    let patches = Patches::new(config);
    for round in 0..rounds.parse().unwrap() {
        // Notes of different lengths, so that a mixture of two is none.
        let number = 7_u32.pow(round % 11);
        let at = UNIX_EPOCH + 20_000 * DAY + Duration::from_millis(number.into());
        let look = look(at, number, Duration::ZERO);
        patches.keep_look(look).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_half_written_note_is_read_while_two_processes_write() {
    let folder = Folder::new("half-written");
    let patches = start(&nowhere(), &folder, &[]);
    let begin = UNIX_EPOCH + 20_000 * DAY;
    let wanted = 9000 * DAY;
    patches.keep_look(look(begin, 0, wanted)).await.unwrap();
    let write = || {
        let mut process = Command::new(env::current_exe().unwrap());
        process
            .args(["--exact", "keep_looks_as_another_process"])
            .env(FOLDER, &folder.0)
            .env(ROUNDS, "300");
        tokio::task::spawn_blocking(move || process.output().unwrap())
    };
    let writers = [write(), write()];
    let mut seen = BTreeSet::new();
    while !writers.iter().all(|writer| writer.is_finished()) {
        let look = patches.last_look().await.expect("a whole note");
        let since = look.at.duration_since(begin).unwrap();
        assert_eq!(since.as_millis(), u128::from(look.failures));
        // The times go up by three days and back again, and what is wanted
        // gets shorter with each way up. It never gets lost.
        assert!(look.leave_alone > wanted / 2, "{look:?}");
        seen.insert(look.failures);
    }
    for writer in writers {
        let output = writer.await.unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert!(seen.len() > 1, "it read while they wrote");
    assert_eq!(folder.content().len(), 1, "nothing left over");
}

/// Two processes get number 5 and number 6 at the same moment. Whoever is
/// last, 6 stays, and neither meets an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_highest_number_stays_when_two_processes_refresh_at_once() {
    let key = test_key();
    // Neither server answers before both processes have asked.
    let both = Arc::new(Barrier::new(2));
    let five = Site::new(Answer::Together(signed(&key, 5, "five"), both.clone())).await;
    let six = Site::new(Answer::Together(signed(&key, 6, "six"), both)).await;
    let folder = Folder::new("processes");
    let refresh = async |source: &Url| {
        let mut process = Command::new(env::current_exe().unwrap());
        process
            .args(["--exact", "refresh_as_another_process", "--nocapture"])
            .env(FOLDER, &folder.0)
            .env(SOURCE, source.as_str())
            .env(KEY, key.public().to_string());
        let run = tokio::task::spawn_blocking(move || process.output());
        let output = run.await.unwrap().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    for round in 1..=100 {
        let (old, new) = tokio::join!(refresh(&five.url), refresh(&six.url));
        assert!(new.contains("uses 6"), "{round}: {new}");
        assert!(old.contains("uses 5") || old.contains("uses 6"), "{old}");

        let restarted = start(&nowhere(), &folder, &[&key]);
        restarted.load_cached().unwrap();
        assert_eq!(restarted.serial(), Some(6), "{round}");
        let note = fs::read_to_string(folder.note()).unwrap();
        assert!(note.contains(":6}"), "{round}: {note}");
        assert_eq!(folder.content().len(), 2, "{round}: nothing left over");
        fs::remove_dir_all(&folder.0).unwrap();
    }
}

/// The same with two parts of one process that know nothing of each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_highest_number_stays_when_two_refresh_in_one_process() {
    let key = test_key();
    let both = Arc::new(Barrier::new(2));
    let five = Site::new(Answer::Together(signed(&key, 5, "five"), both.clone())).await;
    let six = Site::new(Answer::Together(signed(&key, 6, "six"), both)).await;
    let folder = Folder::new("two-parts");
    for _ in 0..50 {
        let (old, new) = (
            start(&five.url, &folder, &[&key]),
            start(&six.url, &folder, &[&key]),
        );
        let refresh = |patches: Patches| tokio::spawn(async move { patches.refresh().await });
        let done = (refresh(old.clone()), refresh(new.clone()));
        assert!(matches!(done.0.await.unwrap(), Ok(Refresh::New(_))));
        assert!(matches!(done.1.await.unwrap(), Ok(Refresh::New(_))));
        assert_eq!(new.serial(), Some(6));
        assert_eq!(old.serial().unwrap(), doc_serial(&old));
        let restarted = start(&nowhere(), &folder, &[&key]);
        restarted.load_cached().unwrap();
        assert_eq!(restarted.serial(), Some(6));
        assert_eq!(folder.content().len(), 2, "nothing left over");
        fs::remove_dir_all(&folder.0).unwrap();
    }
}

/// Another process brings number 6 while number 5 is on its way to this one.
/// Whether that is an error depends on what this version can do with 6.
#[tokio::test]
async fn a_newer_file_that_came_meanwhile_is_used_if_it_can_be() {
    let key = test_key();
    let six = |app: &str| {
        let payload = r#""patches": {"instagram": {"doc_id": "six"}}"#;
        sign(&key, 6, &format!("{{{app}{payload}}}"))
    };
    for (app, can_be_used) in [("", true), (r#""app": {"from": "0.4.0"}, "#, false)] {
        let folder = Folder::new("overtaken");
        let both = Arc::new(Barrier::new(2));
        let slow = Answer::Together(signed(&key, 5, "five"), both.clone());
        let slow = Site::new(slow).await;
        let quick = Site::new(Answer::File(six(app), None)).await;
        let patches = start(&slow.url, &folder, &[&key]);
        let mut config = config(Some(&quick.url), &folder, &[&key]);
        config.app_version = "0.4.0".parse().unwrap();
        let other = Patches::new(config);
        let (result, ()) = tokio::join!(patches.refresh(), async {
            // It has asked by then.
            while slow.asked().is_empty() {
                tokio::task::yield_now().await;
            }
            assert!(matches!(other.refresh().await, Ok(Refresh::New(_))));
            both.wait().await;
        });
        if can_be_used {
            assert!(matches!(result, Ok(Refresh::New(_))), "{result:?}");
            assert_eq!(doc_id(&patches), "six");
        } else {
            let old = Refusal::OldSerial { serial: 5, min: 6 };
            assert!(matches!(result, Err(Error::Refused(e)) if e == old));
            assert_eq!(doc_id(&patches), "the default");
        }
    }
}

/// The number of the file the values in use are from, by the values.
fn doc_serial(patches: &Patches) -> u64 {
    match doc_id(patches).as_str() {
        "five" => 5,
        "six" => 6,
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn debug_output_shows_no_secrets() {
    let (key, folder) = (test_key(), Folder::new("debug"));
    let source = "https://me:pw77@files.example/p?token=hunter2";
    let config = config(Some(&source.parse().unwrap()), &folder, &[&key]);
    let text = format!("{config:?} {:?}", Patches::new(config.clone()));
    assert!(text.contains("https://files.example/p"), "{text}");

    // What a refresh gives out, and its errors. Nothing leaves this machine:
    // the first address refuses the connection, the second is not asked.
    let site = Site::new(Answer::File(signed(&key, 1, "one"), None)).await;
    let link = |link: &str| {
        let mut link: Url = link.parse().unwrap();
        link.set_username("me").unwrap();
        link.set_password(Some("pw77")).unwrap();
        link.set_query(Some("token=hunter2"));
        link
    };
    let good = start(&link(site.url.as_str()), &folder, &[&key]);
    let new = good.refresh().await.unwrap();
    assert!(matches!(new, Refresh::New(_)));
    let mut all = format!("{text} {good:?} {new:?} {:?}", good.current());
    for bad in [nowhere().as_str(), "http://files.example/p"] {
        let error = start(&link(bad), &folder, &[&key]).refresh().await;
        let error = error.unwrap_err();
        all += &format!(" {error:?} {error}");
    }
    assert!(!all.contains("hunter2") && !all.contains("pw77"), "{all}");
}
