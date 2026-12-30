//! Which files are refused, and that nothing in a refused one is run.

#![allow(clippy::unwrap_used, unreachable_pub)]

mod support;

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Registry, Url};
use allmedia_scripts::{Error, Limits, Payload, Refusal, Scripts, extractors, with_scripts};
use allmedia_signed::Kind;
use serde_json::{Value, json};
use support::{BuiltIn, app, builtin, open, payload, test_key, url};

const SOURCE: &str = "function step(input) { return { redirect: 'https://b.example/' }; }";

/// A refused file is no [`Scripts`], and scripts are run from nothing else.
/// So it is enough to see the refusal.
#[test]
fn a_file_that_is_not_right_in_every_way_is_refused() {
    let (key, stranger) = (test_key(), test_key());
    let keys = [key.public()];
    let good = payload(SOURCE).to_string();
    let sign = |kind, serial, payload: &str| key.sign(kind, serial, payload.as_bytes()).unwrap();
    let refusal = |file: &[u8]| match Scripts::open(file, &keys, 7).unwrap_err() {
        Error::Refused(refusal) => refusal,
        other => panic!("{other}"),
    };

    let file = sign(Kind::Scripts, 7, &good);
    let scripts = Scripts::open(&file, &keys, 7).unwrap();
    assert_eq!(scripts.serial(), 7);
    assert_eq!(scripts.payload().ids().collect::<Vec<_>>(), ["site"]);

    assert_eq!(
        Scripts::open(&file, &[], 0),
        Err(Error::Refused(Refusal::NoKeys))
    );
    let mut changed = file.clone();
    changed[60] ^= 1;
    assert_eq!(refusal(&changed), Refusal::BadSignature);
    let foreign = stranger.sign(Kind::Scripts, 7, good.as_bytes()).unwrap();
    assert_eq!(
        refusal(&foreign),
        Refusal::UnknownKey(stranger.public().id())
    );
    for kind in [Kind::Patches, Kind::Update] {
        let found = kind.name().to_owned();
        assert_eq!(refusal(&sign(kind, 7, &good)), Refusal::WrongKind { found });
    }
    let old = sign(Kind::Scripts, 6, &good);
    assert_eq!(refusal(&old), Refusal::OldSerial { serial: 6, min: 7 });
    assert_eq!(refusal(good.as_bytes()), Refusal::NotSigned);

    // Signed, and still not used: a field this version does not know.
    let mut other = payload(SOURCE);
    other["scripts"][0]["only_on"] = json!("windows");
    let file = sign(Kind::Scripts, 8, &other.to_string());
    let error = Scripts::open(&file, &keys, 7).unwrap_err();
    assert!(matches!(error, Error::Payload(_)), "{error}");
    assert!(error.to_string().contains("only_on"), "{error}");
}

/// Two scripts for sites on `a.example` and `b.example`.
fn two(first: &str, second: &str) -> Value {
    let script =
        |id: &str, host: &str| json!({"id": id, "links": [host], "requests": [], "source": SOURCE});
    json!({"scripts": [script(first, "a.example"), script(second, "b.example")]})
}

#[test]
fn scripts_go_in_front_and_unknown_ones_are_left_out() {
    let mut builtin = builtin("a.example");
    builtin.set_fallback(BuiltIn {
        id: "generic",
        host: "b.example",
    });
    let with = |payload: &Value| with_scripts(&open(payload), app(), &builtin, Limits::default());
    assert_eq!(
        with(&two("site", "elsewhere")).ids(),
        ["site", "site", "generic"]
    );
    // One for a site without an extractor has the id of the fallback.
    assert_eq!(
        with(&two("site", "generic")).ids(),
        ["site", "generic", "site", "generic"]
    );
    assert_eq!(with(&json!({"scripts": []})).ids(), builtin.ids());

    // The id is the built-in one itself, so nothing is left over for a file.
    let of_script = with(&two("site", "x")).ids()[0];
    assert!(std::ptr::eq(of_script, builtin.ids()[0]));

    let mut later = two("site", "generic");
    later["app"] = json!({"from": "0.3.1"});
    assert_eq!(with(&later).ids(), builtin.ids());
    assert!(extractors(&open(&later), app(), &builtin, Limits::default()).is_empty());
}

/// A link that no built-in extractor of a site takes, on a host that all the
/// scripts name.
#[test]
fn scripts_are_asked_in_the_order_of_the_built_in_extractors() {
    let mut builtin = builtin("a.example");
    builtin.add(BuiltIn {
        id: "other",
        host: "b.example",
    });
    builtin.set_fallback(BuiltIn {
        id: "generic",
        host: "new.example",
    });
    let script =
        |id: &str| json!({"id": id, "links": ["new.example"], "requests": [], "source": SOURCE});
    let link = url("https://new.example/1");
    for (file, order) in [
        (
            vec!["generic", "other", "site"],
            vec!["site", "other", "generic"],
        ),
        (
            vec!["site", "generic", "other"],
            vec!["site", "other", "generic"],
        ),
        (vec!["generic", "other"], vec!["other", "generic"]),
    ] {
        let scripts: Vec<_> = file.iter().map(|id| script(id)).collect();
        let scripts = open(&json!({ "scripts": scripts }));
        let registry = with_scripts(&scripts, app(), &builtin, Limits::default());
        assert_eq!(registry.ids()[..order.len()], order, "{file:?}");
        assert_eq!(registry.find(&link).unwrap().id(), order[0], "{file:?}");
    }
}

/// Whatever hosts a script names: a link to a protected service is not for it.
#[test]
fn links_of_other_extractors_are_not_taken() {
    let mut builtin = builtin("a.example");
    builtin.add(BuiltIn {
        id: "streaming",
        host: "films.example",
    });
    let scripts = open(&json!({"scripts": [{
        "id": "site",
        "links": ["a.example", "films.example", "new.example"],
        "requests": [],
        "source": SOURCE,
    }]}));
    let all = extractors(&scripts, app(), &builtin, Limits::default());
    let takes = |link: &str| all[0].matches(&url(link));
    assert!(takes("https://a.example/1"));
    assert!(takes("http://www.a.example/1"));
    assert!(takes("https://new.example/1"));
    assert!(!takes("https://films.example/1"));
    assert!(!takes("https://b.example/1"));
    assert!(!takes("ftp://a.example/1"));

    let registry = with_scripts(&scripts, app(), &builtin, Limits::default());
    let found = registry.find(&url("https://films.example/1")).unwrap();
    assert_eq!(found.id(), "streaming");
}

/// A script in front of the built-in extractor of a site changes nothing about
/// the pages from which nothing is ever downloaded.
#[test]
fn a_script_refuses_what_the_built_in_extractor_does() {
    struct Site;
    impl Extractor for Site {
        fn id(&self) -> &'static str {
            "site"
        }

        fn matches(&self, url: &Url) -> bool {
            url.host_str() == Some("a.example")
        }

        fn refuses(&self, url: &Url) -> bool {
            url.path().starts_with("/users/")
        }

        fn extract<'a>(
            &'a self,
            _: &'a ExtractCx,
            _: &'a Url,
        ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
            unreachable!("nobody asks for what is there")
        }
    }
    let mut builtin = Registry::new();
    builtin.add(Site);
    let scripts = open(&json!({"scripts": [{
        "id": "site",
        "links": ["a.example", "new.example"],
        "requests": [],
        "source": SOURCE,
    }]}));
    let registry = with_scripts(&scripts, app(), &builtin, Limits::default());
    assert_eq!(registry.ids(), ["site", "site"]);
    for (link, refused) in [
        ("https://a.example/users/ama", true),
        ("https://a.example/watch/1", false),
        // The built-in one doesn't know this host.
        ("https://new.example/users/ama", false),
    ] {
        let site = registry.site_for(&url(link)).unwrap();
        assert_eq!(site.refuses(&url(link)), refused, "{link}");
    }
}

/// The largest source a file may have can be loaded in the sandbox.
#[test]
fn the_largest_script_fits_the_sandbox() {
    let mut source = SOURCE.to_owned();
    let mut n = 0;
    loop {
        let more = format!("function f{n}(a,b){{var c=a+b*{n};return c>1?[c,'{n}']:{{c:c}}}}");
        if source.len() + more.len() > 128 * 1024 {
            break;
        }
        source.push_str(&more);
        n += 1;
    }
    let payload = payload(&source).to_string();
    let payload = Payload::parse(payload.as_bytes()).unwrap();
    payload.try_load().unwrap();
}
