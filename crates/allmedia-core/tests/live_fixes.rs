//! Sites that change, and signed files that repair their extractors without a
//! new build or a restart.
//!
//! Every key in here is a test key: it is made for one test and signs nothing
//! else.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreError, CoreHandle, FailureKind, Inspection, JobId, JobState,
    LiveFixes, LiveSources,
};
use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, Registry, Url,
};
use allmedia_signed::{Kind, SigningKey};
use allmedia_testkit::{Page, Server, ServerConfig, serve, serve_pages_logged};
use serde_json::{Value, json};
use support::{warnings::Warnings, *};

const PATCHES: &str = "/patches.signed?token=hunter2";
const SCRIPTS: &str = "/scripts.signed?token=hunter2";
const CLIP: &str = "/clip.mp4";
const ID: &str = "changing";

/// The app's extractor for a site that changes. The address of its API has a
/// version in it, 1 unless a patch says otherwise. The API answers with the
/// path of the video. The title tells the version that counts at the end.
#[derive(Clone, Default)]
struct Changing(Arc<AtomicUsize>);

impl Changing {
    fn registry(&self) -> Registry {
        let mut registry = Registry::new();
        registry.add(self.clone());
        registry.set_fallback(Generic);
        registry
    }

    /// How often a page was read.
    fn extractions(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl Extractor for Changing {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        url.path().starts_with("/watch/")
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            if url.path() == "/watch/gone" {
                return Err(ExtractError::NotFound);
            }
            let version = cx.patches().str(ID, "version", "1");
            let api = url.join(&format!("/api/{version}")).unwrap();
            let reply = cx.net().send_builder_any(cx.net().get(api)).await?;
            let status = reply.status();
            let text = reply.text().await?;
            if !status.is_success() || !text.starts_with('/') {
                return Err(ExtractError::parse(ID, format!("API version {version}")));
            }
            let clip = url.join(&text).unwrap();
            let title = format!("API {}", cx.patches().str(ID, "version", "1"));
            page(url, &title, vec![mp4("720", 720, clip)])
        })
    }
}

/// A server with the site and the signed files on it. The site is as the
/// app's extractor knows it.
async fn site() -> Server {
    let server = serve(ServerConfig::new(100 * KIB)).await;
    server.add_file(CLIP, 200 * KIB, "\"clip\"");
    server.add_body("/api/1", CLIP.into(), "\"1\"");
    server
}

/// The version of the API is another one from now on.
fn api_moves_to(server: &Server, version: u32) {
    server.expire(&format!("/api/{}", version - 1));
    server.add_body(&format!("/api/{version}"), CLIP.into(), "\"new\"");
}

fn test_key() -> SigningKey {
    SigningKey::from_pkcs8(&SigningKey::generate().unwrap()).unwrap()
}

fn publish(server: &Server, path: &str, file: Vec<u8>) {
    // Its number stands in the file; the ETag has to differ, and does.
    let etag = format!("\"{:02x?}\"", &file[file.len() - 8..]);
    server.add_body(path, file, &etag);
}

/// Values that name this version of the API.
fn version(version: &str) -> Value {
    json!({"patches": {ID: {"version": version}}})
}

fn publish_patches(server: &Server, key: &SigningKey, number: u64, payload: &Value) {
    let file = key.sign(Kind::Patches, number, payload.to_string().as_bytes());
    publish(server, PATCHES, file.unwrap());
}

/// For [`publish_script`]: a script for links of another site.
const NO_USE: &str = "";

fn publish_script(server: &Server, key: &SigningKey, number: u64, source: &str) {
    let (host, source) = match source {
        NO_USE => ("other.example", "function step() { return {}; }"),
        source => ("127.0.0.1", source),
    };
    let payload = json!({"scripts": [{
        "id": ID,
        "links": [host],
        "requests": [host],
        "source": source,
    }]});
    let file = key.sign(Kind::Scripts, number, payload.to_string().as_bytes());
    publish(server, SCRIPTS, file.unwrap());
}

/// Both files from this server, and a look whenever a page isn't understood.
fn live(server: &Server, key: &SigningKey, dir: &Path) -> LiveFixes {
    let sources = LiveSources {
        patches: Some(server.url_for(PATCHES)),
        scripts: Some(server.url_for(SCRIPTS)),
    };
    let mut live = LiveFixes::new(vec![key.public()], sources, dir.join("live-fixes"));
    live.look_again_after = Duration::ZERO;
    live
}

fn with_live(dir: &TestDir, extractor: &Changing, live: LiveFixes) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.extractors = extractor.registry();
    cfg.live_fixes = Some(live);
    cfg
}

fn page_of(server: &Server) -> String {
    server.url_for("/watch/1?sig=hunter2").to_string()
}

/// Waits for the end of the look at the start.
async fn first_look(core: &CoreHandle) {
    let is_over = || core.live_fixes().looked_at.is_some();
    wait_until("the first look", is_over).await;
}

/// The numbers of the patches and the scripts in use.
fn in_use(core: &CoreHandle) -> (Option<u64>, Option<u64>) {
    let now = core.live_fixes();
    (now.patches, now.scripts)
}

/// Reads a page and tells whether that worked. If the page isn't understood,
/// there was a look for newer files when this returns.
async fn is_understood(core: &CoreHandle, page: &str) -> bool {
    match core.inspect(page).await {
        Ok(_) => true,
        Err(CoreError::Failed(e)) if e.facts.page_not_understood => false,
        Err(e) => panic!("{e:?}"),
    }
}

/// Adds the page, and waits until its download has failed because the page
/// isn't understood.
async fn fails_as_changed(core: &CoreHandle, page: &str) -> JobId {
    let id = core.add(AddRequest::new(page)).await.unwrap();
    let (failed, reason) = wait_for_failure(core, id).await;
    assert_eq!(failed.details.failure, Some(FailureKind::Internal));
    assert!(failed.details.facts.page_not_understood, "{reason}");
    id
}

async fn assert_downloaded(core: &CoreHandle, id: JobId, server: &Server) {
    let done = wait_for(core, id, "the end", |j| j.state.is_terminal()).await;
    assert_eq!(done.state, JobState::Completed);
    let clip = server.add_file(CLIP, 200 * KIB, "\"clip\"");
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *clip);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_value_repairs_a_site_while_the_app_runs() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    publish_patches(&server, &key, 1, &json!({"patches": {}}));
    let dir = temp_dir("live-value");
    let live = live(&server, &key, &dir);
    let core = Core::spawn(with_live(&dir, &extractor, live))
        .await
        .unwrap();
    first_look(&core).await;
    assert_eq!(in_use(&core), (Some(1), None));

    api_moves_to(&server, 2);
    let id = fails_as_changed(&core, &page_of(&server)).await;
    assert_eq!(extractor.extractions(), 1, "there was nothing new to try");

    publish_patches(&server, &key, 2, &version("2"));
    core.resume(id).await.unwrap();
    assert_downloaded(&core, id, &server).await;
    assert_eq!(in_use(&core), (Some(2), None));
    assert_eq!(extractor.extractions(), 3, "the page was tried once more");
    core.shutdown().await.unwrap();
}

/// The API answers with JSON all of a sudden, in which the built-in extractor
/// finds nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_takes_over_from_an_extractor_whose_page_has_changed() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    let dir = temp_dir("live-script");
    let live = live(&server, &key, &dir);
    let core = Core::spawn(with_live(&dir, &extractor, live))
        .await
        .unwrap();
    server.add_body("/api/1", format!(r#"{{"src": "{CLIP}"}}"#).into(), "\"2\"");
    let id = fails_as_changed(&core, &page_of(&server)).await;

    publish_script(
        &server,
        &key,
        7,
        "function step(input) {
            var site = input.url.split('/').slice(0, 3).join('/');
            if (!input.reply) {
                return { request: { url: site + '/api/1' } };
            }
            var src = site + JSON.parse(input.reply.text).src;
            var format = { id: '720', kind: 'muxed', ext: 'mp4', url: src };
            return { media: { id: '1', title: 'By script', formats: [format] } };
        }",
    );
    // A script that gets no time on a busy machine is given up on after two
    // seconds, and then the page isn't understood once more.
    for _ in 0..10 {
        core.resume(id).await.unwrap();
        let end = wait_for(&core, id, "the end", |j| j.state.is_terminal()).await;
        assert_eq!(in_use(&core), (None, Some(7)));
        if end.state == JobState::Completed {
            break;
        }
    }
    assert_downloaded(&core, id, &server).await;
    let title = job(&core, id).await.details.title;
    assert_eq!(title.as_deref(), Some("By script"));
    core.shutdown().await.unwrap();
}

/// Not only when a page isn't understood.
#[tokio::test(flavor = "multi_thread")]
async fn newer_files_are_looked_for_again_and_again() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    let dir = temp_dir("live-again");
    let mut live = live(&server, &key, &dir);
    live.look_every = Duration::from_millis(20);
    live.look_again_after = Duration::from_secs(60 * 60);
    let core = Core::spawn(with_live(&dir, &extractor, live))
        .await
        .unwrap();
    // There is nothing at first, which is a failure, and later there is.
    first_look(&core).await;
    assert!(core.live_fixes().look_failed);
    publish_script(&server, &key, 1, "function step() { return {}; }");
    api_moves_to(&server, 2);
    for number in 1..4 {
        publish_patches(&server, &key, number, &version("2"));
        let is_here = || in_use(&core) == (Some(number), Some(1)) && !core.live_fixes().look_failed;
        wait_until("the new file", is_here).await;
    }
    assert!(is_understood(&core, &page_of(&server)).await);
    assert_eq!(extractor.extractions(), 1);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_is_being_read_keeps_what_it_began_with() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    server.add_body("/api/2", CLIP.into(), "\"2\"");
    let gate = server.hold("/api/1", 0);
    let dir = temp_dir("live-meanwhile");
    let mut live = live(&server, &key, &dir);
    live.look_every = Duration::from_millis(20);
    let core = Core::spawn(with_live(&dir, &extractor, live))
        .await
        .unwrap();
    let title = async || match core.inspect(&page_of(&server)).await {
        Ok(Inspection::Media { info, .. }) => info.title,
        other => panic!("{other:?}"),
    };
    let (began_before, began_after) = tokio::join!(title(), async {
        gate.holds(1).await;
        publish_patches(&server, &key, 1, &version("2"));
        wait_until("the new file", || in_use(&core).0 == Some(1)).await;
        let began_after = title().await;
        gate.open();
        began_after
    });
    assert_eq!((&*began_before, &*began_after), ("API 1", "API 2"));
    core.shutdown().await.unwrap();
}

#[tokio::test]
async fn without_a_network_the_cached_files_are_used() {
    let (log, _guard) = Warnings::listen_here();
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    api_moves_to(&server, 2);
    publish_patches(&server, &key, 3, &version("2"));
    publish_script(&server, &key, 4, "function step() { return {}; }");
    let dir = temp_dir("live-offline");
    let live = live(&server, &key, &dir);
    let cfg = with_live(&dir, &extractor, live.clone());
    let core = Core::spawn(cfg.clone()).await.unwrap();
    first_look(&core).await;
    core.shutdown().await.unwrap();
    let told = log.with("a signed file is in use");
    assert_eq!(told.len(), 2, "{told:?}");
    for (kind, number) in [("patches", 3), ("scripts", 4)] {
        let line = format!("kind={kind} number={number} count=1 from=\"source\"");
        assert!(told.iter().any(|told| told.contains(&line)), "{told:?}");
    }

    // Nobody listens there.
    let nowhere = Url::parse("http://127.0.0.1:1/f?token=hunter2").unwrap();
    let mut offline = cfg;
    let live = offline.live_fixes.as_mut().unwrap();
    live.sources.patches = Some(nowhere.clone());
    live.sources.scripts = Some(nowhere);
    let core = Core::spawn(offline.clone()).await.unwrap();
    assert_eq!(in_use(&core), (Some(3), Some(4)), "at once");
    assert_eq!(core.live_fixes().looked_at, None);
    let id = core.add(AddRequest::new(page_of(&server))).await.unwrap();
    assert_downloaded(&core, id, &server).await;
    first_look(&core).await;
    assert!(core.live_fixes().look_failed);
    assert_eq!(in_use(&core), (Some(3), Some(4)));
    core.shutdown().await.unwrap();
    assert_eq!(log.with("from=\"cache\"").len(), 2);

    // The values that are built in count again, and the log has a line on it.
    let cached = dir.join("live-fixes").join("patches.signed");
    let mut damaged = std::fs::read(&cached).unwrap();
    damaged[60] ^= 1;
    std::fs::write(&cached, damaged).unwrap();
    let core = Core::spawn(offline).await.unwrap();
    assert_eq!(in_use(&core), (None, Some(4)));
    let told = log.with("in the cache can't be used");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("kind=patches"), "{told:?}");
    assert!(told[0].contains("the signature of the file is wrong"));
    assert!(!is_understood(&core, &page_of(&server)).await);
    core.shutdown().await.unwrap();
    assert_eq!(log.with("hunter2"), [""; 0]);
}

#[tokio::test]
async fn a_file_that_may_not_be_used_changes_nothing() {
    let (log, _guard) = Warnings::listen_here();
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    api_moves_to(&server, 2);
    publish_patches(&server, &key, 5, &version("2"));
    publish_script(&server, &key, 1, "function step() { return {}; }");
    let dir = temp_dir("live-refused");
    let live = live(&server, &key, &dir);
    let core = Core::spawn(with_live(&dir, &extractor, live))
        .await
        .unwrap();
    first_look(&core).await;
    let good = page_of(&server);
    assert!(is_understood(&core, &good).await);
    let refused = async |what: &str, why: &str, publish: &dyn Fn()| {
        publish();
        // The next page finds the site changed, which makes the app look.
        server.expire("/api/2");
        let before = log.with("a signed file can't be used").len();
        assert!(!is_understood(&core, &good).await, "{what}");
        server.add_body("/api/2", CLIP.into(), "\"back\"");
        let told = log.with("a signed file can't be used");
        assert_eq!(told.len(), before + 1, "{what}: {told:?}");
        let line = &told[before];
        assert!(line.contains("kind=patches"), "{what}: {line}");
        assert!(line.contains(why), "{what}: {line}");
        assert_eq!(in_use(&core), (Some(5), Some(1)), "{what}");
        assert!(is_understood(&core, &good).await, "{what}");
    };
    let (new, stranger) = (version("3"), test_key());
    refused("a stranger's", "signed with the unknown key", &|| {
        publish_patches(&server, &stranger, 6, &new);
    })
    .await;
    refused("changed", "the signature of the file is wrong", &|| {
        let file = key.sign(Kind::Patches, 6, new.to_string().as_bytes());
        let mut file = file.unwrap();
        file[60] ^= 1;
        publish(&server, PATCHES, file);
    })
    .await;
    refused("an older one", "it is number 4, and number 5", &|| {
        publish_patches(&server, &key, 4, &new);
    })
    .await;
    refused(
        "for another version",
        "for other versions of the app",
        &|| {
            let mut new = new.clone();
            new["app"] = json!({"from": "99.0.0"});
            publish_patches(&server, &key, 6, &new);
        },
    )
    .await;
    core.shutdown().await.unwrap();
    assert_eq!(log.with("hunter2"), [""; 0]);
}

/// A failure of any other kind is no reason to look, and neither is one right
/// after a look.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_page_that_is_not_understood_makes_the_app_look() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    let looks = || server.state.requests_to(PATCHES).len();
    let dir = temp_dir("live-when");
    let often = live(&server, &key, &dir);
    let core = Core::spawn(with_live(&dir, &extractor, often.clone()))
        .await
        .unwrap();
    first_look(&core).await;
    let gone = server.url_for("/watch/gone").to_string();
    core.inspect(&gone).await.unwrap_err();
    assert!(is_understood(&core, &page_of(&server)).await);
    assert_eq!(looks(), 1);
    server.expire("/api/1");
    assert!(!is_understood(&core, &page_of(&server)).await);
    assert_eq!(looks(), 2);
    core.shutdown().await.unwrap();

    let mut usual = often;
    usual.look_again_after = Duration::from_secs(5 * 60);
    let core = Core::spawn(with_live(&dir, &extractor, usual))
        .await
        .unwrap();
    first_look(&core).await;
    fails_as_changed(&core, &page_of(&server)).await;
    assert_eq!(looks(), 2, "not even at the start");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_wants_to_be_left_alone_is() {
    let busy = |path: &str| {
        let page = Page::new(path, "text/plain", "busy").with_status(503);
        page.with_header("Retry-After", "3600")
    };
    let files = serve_pages_logged(vec![busy(PATCHES), busy(SCRIPTS)]).await;
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    let dir = temp_dir("live-busy");
    let mut live = live(&server, &key, &dir);
    let address = |path: &str| Url::parse(&format!("{}{path}", files.base)).unwrap();
    live.sources.patches = Some(address(PATCHES));
    live.sources.scripts = Some(address(SCRIPTS));
    let core = Core::spawn(with_live(&dir, &extractor, live))
        .await
        .unwrap();
    first_look(&core).await;
    assert!(core.live_fixes().look_failed);
    server.expire("/api/1");
    for _ in 0..3 {
        assert!(!is_understood(&core, &page_of(&server)).await);
    }
    // Nor does the app try again by itself, as it does with a page.
    assert_eq!(files.requests_to(PATCHES).len(), 1);
    assert_eq!(files.requests_to(SCRIPTS).len(), 1);
    core.shutdown().await.unwrap();
}

/// Every call of the command line is a start.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_does_not_forget_what_a_server_wants() {
    let busy = |path: &str| {
        let page = Page::new(path, "text/plain", "busy").with_status(503);
        page.with_header("Retry-After", "86400")
    };
    let files = serve_pages_logged(vec![busy(PATCHES), busy(SCRIPTS)]).await;
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    server.expire("/api/1");
    let dir = temp_dir("live-restarts");
    let mut live = live(&server, &key, &dir);
    let address = |path: &str| Url::parse(&format!("{}{path}", files.base)).unwrap();
    live.sources.patches = Some(address(PATCHES));
    live.sources.scripts = Some(address(SCRIPTS));
    for start in 1..=3 {
        let core = Core::spawn(with_live(&dir, &extractor, live.clone())).await;
        let core = core.unwrap();
        first_look(&core).await;
        assert!(core.live_fixes().look_failed);
        assert!(!is_understood(&core, &page_of(&server)).await);
        core.shutdown().await.unwrap();
        assert_eq!(files.requests_to(PATCHES).len(), 1, "start {start}");
        assert_eq!(files.requests_to(SCRIPTS).len(), 1, "start {start}");
    }
}

/// The usual case at first: values, and no scripts.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_not_published_is_no_failure() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    server.state.expired_status.store(404, Ordering::SeqCst);
    api_moves_to(&server, 2);
    publish_patches(&server, &key, 1, &version("2"));
    let dir = temp_dir("live-one-file");
    let live = live(&server, &key, &dir);
    let start = async || {
        let core = Core::spawn(with_live(&dir, &extractor, live.clone())).await;
        core.unwrap()
    };
    let core = start().await;
    first_look(&core).await;
    assert!(!core.live_fixes().look_failed);
    assert_eq!(in_use(&core), (Some(1), None));
    assert!(is_understood(&core, &page_of(&server)).await);
    core.shutdown().await.unwrap();

    // An earlier script is still used when it is gone from the server.
    publish_script(&server, &key, 1, NO_USE);
    server.expire("/api/2");
    let core = start().await;
    assert!(!is_understood(&core, &page_of(&server)).await);
    assert_eq!(in_use(&core), (Some(1), Some(1)));
    server.expire(SCRIPTS);
    assert!(!is_understood(&core, &page_of(&server)).await);
    assert_eq!(server.state.requests_to(SCRIPTS).len(), 3);
    assert_eq!(in_use(&core), (Some(1), Some(1)));
    assert!(!core.live_fixes().look_failed);
    core.shutdown().await.unwrap();
    let core = start().await;
    assert_eq!(in_use(&core), (Some(1), Some(1)));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_live_fixes_nothing_is_asked_or_written() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    publish_patches(&server, &key, 1, &version("2"));
    api_moves_to(&server, 2);
    let dir = temp_dir("live-off");
    assert!(CoreConfig::new(&*dir).live_fixes.is_none());

    let mut no_key = live(&server, &key, &dir);
    no_key.keys.clear();
    let mut no_source = live(&server, &key, &dir);
    no_source.sources = LiveSources::default();
    for live in [None, Some(no_key), Some(no_source)] {
        let mut cfg = with_live(&dir, &extractor, self::live(&server, &key, &dir));
        cfg.live_fixes = live;
        let core = Core::spawn(cfg).await.unwrap();
        fails_as_changed(&core, &page_of(&server)).await;
        let plain = server.url().to_string();
        let id = core.add(AddRequest::new(plain)).await.unwrap();
        wait_for(&core, id, "the end", is(JobState::Completed)).await;
        assert_eq!(core.live_fixes(), Default::default());
        core.shutdown().await.unwrap();
    }
    assert_eq!(extractor.extractions(), 3, "no page was tried again");
    assert_eq!(server.state.requests_to(PATCHES), []);
    assert_eq!(server.state.requests_to(SCRIPTS), []);
    let made = std::fs::read_dir(&*dir).unwrap();
    let made: Vec<_> = made.map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(made, ["downloads"]);
}

/// The other file is held for the whole test, so whatever waited for it would
/// never go on. A page waits ten seconds for a look and then gives up.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_has_come_is_used_while_the_other_is_held() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    publish_patches(&server, &key, 1, &json!({"patches": {}}));
    publish_script(&server, &key, 1, NO_USE);
    let dir = temp_dir("live-one-held");
    let live = live(&server, &key, &dir);
    let core = Core::spawn(with_live(&dir, &extractor, live)).await;
    let core = core.unwrap();
    first_look(&core).await;

    api_moves_to(&server, 2);
    publish_patches(&server, &key, 2, &version("2"));
    let scripts = server.hold(SCRIPTS, 0);
    assert!(is_understood(&core, &page_of(&server)).await);
    // The page needs only the values, and may be done before this is asked for.
    scripts.holds(1).await;
    assert_eq!(in_use(&core), (Some(2), Some(1)));
    core.shutdown().await.unwrap();

    // The other way round, at a start.
    scripts.open();
    let gate = server.hold(PATCHES, 0);
    publish_script(&server, &key, 3, NO_USE);
    let dir = temp_dir("live-other-held");
    let live = self::live(&server, &key, &dir);
    let core = Core::spawn(with_live(&dir, &extractor, live)).await;
    let core = core.unwrap();
    gate.holds(1).await;
    wait_until("the script", || in_use(&core) == (None, Some(3))).await;
    core.shutdown().await.unwrap();
}

/// The first of the two files doesn't help. The page is tried with it, and
/// waits on for the other one.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_waits_for_the_second_file_if_the_first_does_not_help() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    let dir = temp_dir("live-both");
    let live = live(&server, &key, &dir);
    let core = Core::spawn(with_live(&dir, &extractor, live)).await;
    let core = core.unwrap();
    first_look(&core).await;

    api_moves_to(&server, 2);
    publish_script(&server, &key, 1, NO_USE);
    publish_patches(&server, &key, 1, &version("2"));
    let gate = server.hold(PATCHES, 0);
    let page = page_of(&server);
    let (is_understood, ()) = tokio::join!(is_understood(&core, &page), async {
        let tried = || extractor.extractions() == 2;
        wait_until("another try with the script", tried).await;
        gate.open();
    });
    assert!(is_understood);
    assert_eq!(extractor.extractions(), 3);
    assert_eq!(in_use(&core), (Some(1), Some(1)));
    core.shutdown().await.unwrap();
}

/// The answers are held for the whole test, so whatever waited for them would
/// never go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_never_answers_holds_up_nothing() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    publish_patches(&server, &key, 1, &version("2"));
    publish_script(&server, &key, 1, "function step() { return {}; }");
    let gates = [server.hold(PATCHES, 0), server.hold(SCRIPTS, 0)];
    let dir = temp_dir("live-silent");
    let live = live(&server, &key, &dir);
    let core = Core::spawn(with_live(&dir, &extractor, live))
        .await
        .unwrap();
    for gate in &gates {
        gate.holds(1).await;
    }
    for link in [server.url().to_string(), page_of(&server)] {
        let id = core.add(AddRequest::new(link)).await.unwrap();
        wait_for(&core, id, "the end", is(JobState::Completed)).await;
    }
    assert_eq!(core.live_fixes(), Default::default(), "it is still at it");
    core.shutdown().await.unwrap();
    assert_eq!(core.live_fixes(), Default::default(), "and never got there");
    assert!(gates.iter().all(|gate| gate.held() == 1));
    let made = files_in(&dir.join("live-fixes"));
    let notes = ["patches.looked.json", "scripts.looked.json"];
    assert_eq!(made, notes, "that it was asked, and nothing else");
}

/// Their names, without the locks.
fn files_in(folder: &Path) -> Vec<String> {
    let files = std::fs::read_dir(folder).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.filter(|name| !name.ends_with(".lock")).collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread")]
async fn two_cores_with_one_folder_end_with_the_newer_file() {
    let (server, key, extractor) = (site().await, test_key(), Changing::default());
    api_moves_to(&server, 2);
    publish_patches(&server, &key, 1, &version("1"));
    publish_script(&server, &key, 1, NO_USE);
    let dir = temp_dir("live-two");
    let mut live = live(&server, &key, &dir);
    let start = async |live: &LiveFixes| {
        let core = Core::spawn(with_live(&dir, &extractor, live.clone())).await;
        core.unwrap()
    };
    let core = start(&live).await;
    first_look(&core).await;
    core.shutdown().await.unwrap();

    publish_patches(&server, &key, 2, &version("2"));
    publish_script(&server, &key, 2, NO_USE);
    let gates = [server.hold(PATCHES, 0), server.hold(SCRIPTS, 0)];
    let (one, two) = tokio::join!(start(&live), start(&live));
    for core in [&one, &two] {
        assert_eq!(in_use(core), (Some(1), Some(1)), "from the folder");
    }
    // Neither looks at the start, so soon after the last look. Both do for a
    // page.
    let page = page_of(&server);
    let (by_one, by_two, ()) = tokio::join!(
        is_understood(&one, &page),
        is_understood(&two, &page),
        async {
            for gate in &gates {
                gate.holds(2).await;
            }
            for gate in &gates {
                gate.open();
            }
        }
    );
    assert!(by_one && by_two);
    for core in [&one, &two] {
        wait_until("both files", || in_use(core) == (Some(2), Some(2))).await;
        core.shutdown().await.unwrap();
    }
    live.sources = LiveSources::default();
    let later = start(&live).await;
    assert_eq!(in_use(&later), (Some(2), Some(2)), "it is in the folder");
    later.shutdown().await.unwrap();
}
