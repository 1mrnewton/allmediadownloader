//! The published file of scripts: fetched, checked and kept, in one folder
//! with the patches.

#![allow(clippy::unwrap_used, unreachable_pub)]

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use allmedia_extract::{Extraction, Registry};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_patches::Patches;
use allmedia_scripts::{Config, FetchError, Refresh, Refusal, ScriptFetcher, Scripts};
use allmedia_signed::{Kind, SigningKey};
use allmedia_testkit::{Server, ServerConfig, serve};
use serde_json::json;
use support::{app, builtin, cx, limits, payload, test_key, url};

const FILE: &str = "/scripts.signed";

/// A folder in `target`, gone after the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("scripts-{name}-{}", std::process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    fn config(&self, source: Url, key: &SigningKey) -> Config {
        let net = Net::new(&NetConfig {
            retry: RetryPolicy::NONE,
            ..NetConfig::default()
        });
        let mut config = Config::new(net.unwrap(), &self.0, app());
        config.source = Some(source);
        config.keys = vec![key.public()];
        config
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Publishes a file whose one script answers with a file of this name.
fn publishes(server: &Server, key: &SigningKey, serial: u64, name: &str) {
    let source = format!(
        "function step(input) {{
            return {{ file: {{ name: '{name}', url: 'https://cdn.example/1' }} }}; }}"
    );
    let payload = payload(&source).to_string();
    let file = key.sign(Kind::Scripts, serial, payload.as_bytes()).unwrap();
    server.add_body(FILE, file, &format!("\"v{serial}\""));
}

/// The way an app uses it.
fn registry(fetcher: &ScriptFetcher) -> Registry {
    let builtin = builtin("127.0.0.1");
    match fetcher.current() {
        None => builtin,
        Some(file) => {
            allmedia_scripts::with_scripts(&Scripts::from(&*file), app(), &builtin, limits())
        }
    }
}

/// The name in the answer to a link. `built-in`: no script answered.
async fn answer(fetcher: &ScriptFetcher) -> String {
    let link = url("http://127.0.0.1:9/v");
    match registry(fetcher).extract(&cx(), &link).await.unwrap() {
        Extraction::File(file) => file.name,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_published_file_is_checked_and_used_from_the_cache_without_network() {
    let (key, folder) = (test_key(), Folder::new("fetch"));
    let server = serve(ServerConfig::new(1)).await;
    publishes(&server, &key, 5, "five");
    let config = folder.config(server.url_for(FILE), &key);
    let scripts = ScriptFetcher::new(config.clone());
    assert!(scripts.load_cached().unwrap().is_none());
    assert_eq!(answer(&scripts).await, "built-in");

    assert!(matches!(scripts.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(scripts.serial(), Some(5));
    assert_eq!(answer(&scripts).await, "five");
    assert_eq!(scripts.refresh().await.unwrap(), Refresh::NothingNew);
    let asked = server.state.requests_to(FILE);
    let etags: Vec<_> = asked.iter().map(|r| r.header("if-none-match")).collect();
    assert_eq!(etags, [None, Some("\"v5\"")]);

    // An older one, one of a stranger, a changed one and one for something
    // else: the script in use stays.
    let patches = key.sign(Kind::Patches, 6, br#"{"patches": {}}"#).unwrap();
    let mut changed = key.sign(Kind::Scripts, 6, br#"{"scripts": []}"#).unwrap();
    changed[60] ^= 1;
    let refused = async |expected: fn(&Refusal) -> bool| {
        match scripts.refresh().await {
            Err(FetchError::Refused(e)) => assert!(expected(&e), "{e:?}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(answer(&scripts).await, "five");
    };
    publishes(&server, &key, 4, "four");
    refused(|e| *e == Refusal::OldSerial { serial: 4, min: 5 }).await;
    publishes(&server, &test_key(), 6, "stranger");
    refused(|e| matches!(e, Refusal::UnknownKey(_))).await;
    server.add_body(FILE, changed, "");
    refused(|e| *e == Refusal::BadSignature).await;
    server.add_body(FILE, patches, "");
    refused(|e| matches!(e, Refusal::WrongKind { .. })).await;

    // The next start, without network.
    let mut offline = config.clone();
    offline.source = Some(url("http://127.0.0.1:1/scripts.signed"));
    let restarted = ScriptFetcher::new(offline);
    assert!(restarted.load_cached().unwrap().is_some());
    assert_eq!(answer(&restarted).await, "five");
    assert!(matches!(restarted.refresh().await, Err(FetchError::Net(_))));
    assert_eq!(answer(&restarted).await, "five");

    // Taken back.
    let none = json!({"scripts": []}).to_string();
    let none = key.sign(Kind::Scripts, 6, none.as_bytes()).unwrap();
    server.add_body(FILE, none, "");
    assert!(matches!(scripts.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(answer(&scripts).await, "built-in");
}

/// As a later version of the file might look.
#[tokio::test]
async fn the_number_of_a_file_that_can_not_be_read_counts() {
    let (key, folder) = (test_key(), Folder::new("unreadable"));
    let server = serve(ServerConfig::new(1)).await;
    publishes(&server, &key, 5, "five");
    let scripts = ScriptFetcher::new(folder.config(server.url_for(FILE), &key));
    assert!(matches!(scripts.refresh().await, Ok(Refresh::New(_))));
    let later = br#"{"scripts": [], "only_on": "windows"}"#;
    server.add_body(FILE, key.sign(Kind::Scripts, 9, later).unwrap(), "");
    let error = scripts.refresh().await.unwrap_err();
    assert!(matches!(error, FetchError::Payload(_)), "{error:?}");
    let said = error.to_string();
    assert!(said.contains("set of scripts") && said.contains("only_on"));
    publishes(&server, &key, 7, "seven");
    let error = scripts.refresh().await.unwrap_err();
    let old = Refusal::OldSerial { serial: 7, min: 9 };
    assert!(matches!(error, FetchError::Refused(e) if e == old));
    assert_eq!(answer(&scripts).await, "five");
}

/// The numbers of the two kinds have nothing to do with each other.
#[tokio::test]
async fn scripts_and_patches_share_a_folder() {
    let (key, folder) = (test_key(), Folder::new("shared"));
    let server = serve(ServerConfig::new(1)).await;
    publishes(&server, &key, 9, "nine");
    let values = br#"{"patches": {"site": {"id": "abc"}}}"#;
    let file = key.sign(Kind::Patches, 2, values).unwrap();
    server.add_body("/patches.signed", file, "\"p\"");

    let start = || {
        let patches = folder.config(server.url_for("/patches.signed"), &key);
        let scripts = folder.config(server.url_for(FILE), &key);
        (Patches::new(patches), ScriptFetcher::new(scripts))
    };
    let (patches, scripts) = start();
    assert!(matches!(scripts.refresh().await, Ok(Refresh::New(_))));
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    let (patches, scripts) = start();
    patches.load_cached().unwrap();
    scripts.load_cached().unwrap();
    assert_eq!((patches.serial(), scripts.serial()), (Some(2), Some(9)));
    assert_eq!(patches.values().str("site", "id", ""), "abc");
    assert_eq!(answer(&scripts).await, "nine");
}

#[tokio::test]
async fn debug_output_shows_no_secrets() {
    let (key, folder) = (test_key(), Folder::new("debug"));
    let server = serve(ServerConfig::new(1)).await;
    publishes(&server, &key, 1, "one");
    let source = format!(
        "{}?token=hunter2",
        server.url_for(FILE).as_str().replace("://", "://me:pw77@")
    );
    server.redirect(&format!("{FILE}?token=hunter2"), FILE);
    let config = folder.config(url(&source), &key);
    let scripts = ScriptFetcher::new(config.clone());
    let new = scripts.refresh().await.unwrap();
    let file = scripts.current().unwrap();
    let one = Scripts::from(&*file);
    let ours = allmedia_scripts::extractors(&one, app(), &builtin("127.0.0.1"), limits());
    server.expire(FILE);
    let error = scripts.refresh().await.unwrap_err();
    let text =
        format!("{config:?} {scripts:?} {new:?} {file:?} {one:?} {ours:?} {error:?} {error}");
    assert!(text.contains(FILE), "{text}");
    assert!(
        !text.contains("hunter2") && !text.contains("pw77"),
        "{text}"
    );
}
