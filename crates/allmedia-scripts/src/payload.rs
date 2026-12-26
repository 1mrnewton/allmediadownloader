use std::{collections::HashSet, fmt, sync::Arc};

use allmedia_js::Sandbox;
use allmedia_patches::Version;
use allmedia_signed::{Kind, PublicKey, Refusal, verify};
use serde::Deserialize;

use crate::{
    Limits, hosts,
    run::{ENTRY, sandbox_limits},
};

/// The most scripts in a file.
const MAX_SCRIPTS: usize = 32;
/// The most hosts in one list.
const MAX_HOSTS: usize = 32;
/// The longest id of an extractor, in bytes.
const MAX_ID: usize = 64;
/// The longest source text of one script, in bytes. The whole file has at most
/// [`allmedia_signed::MAX_LEN`].
const MAX_SOURCE: usize = 128 * 1024;

/// The extractor that says of film and music services that their media is
/// protected. No script may take its place.
const PROTECTED_SERVICES: &str = "streaming";

/// One extractor as a script.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Script {
    /// Of the built-in extractor it stands in for.
    pub(crate) id: String,
    /// The hosts whose links it takes, with their subdomains.
    pub(crate) links: Vec<String>,
    /// The hosts it may ask, with their subdomains.
    pub(crate) requests: Vec<String>,
    pub(crate) source: String,
}

impl fmt::Debug for Script {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Script")
            .field("id", &self.id)
            .field("links", &self.links)
            .field("requests", &self.requests)
            .field("source_len", &self.source.len())
            .finish()
    }
}

/// What a file of scripts says, with nothing known about who wrote it. For the
/// tool that signs one. An app uses [`Scripts`].
#[derive(Debug, Clone, PartialEq)]
pub struct Payload {
    from: Option<Version>,
    before: Option<Version>,
    scripts: Vec<Arc<Script>>,
}

impl Payload {
    /// Reads the JSON of a file of scripts. Runs nothing.
    ///
    /// It is strict, because a field with an unknown name may be a condition
    /// this version does not know to check: such a field, a name that comes
    /// twice and everything beyond a limit make the whole file unusable.
    pub fn parse(json: &[u8]) -> Result<Self, BadPayload> {
        let file: File = serde_json::from_slice(json).map_err(|e| BadPayload(e.to_string()))?;
        let (from, before) = match file.app {
            Some(app) => app.range()?,
            None => (None, None),
        };
        if file.scripts.len() > MAX_SCRIPTS {
            return bad(format!("more than {MAX_SCRIPTS} scripts"));
        }
        let mut ids = HashSet::new();
        for script in &file.scripts {
            let id = &script.id;
            check(script)?;
            if !ids.insert(id) {
                return bad(format!("`{id}` is there twice"));
            }
        }
        Ok(Self {
            from,
            before,
            scripts: file.scripts.into_iter().map(Arc::new).collect(),
        })
    }

    /// Whether the scripts are meant for this version of the app.
    pub fn is_for(&self, app: Version) -> bool {
        self.from.is_none_or(|from| from <= app) && self.before.is_none_or(|before| app < before)
    }

    /// The ids of the extractors there is a script for.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.scripts.iter().map(|script| script.id.as_str())
    }

    /// Whether a script may ask this very machine. That is for tests, and
    /// nothing to publish.
    pub fn is_for_tests(&self) -> bool {
        self.scripts.iter().any(|script| {
            hosts::has_test_door(&script.links) || hosts::has_test_door(&script.requests)
        })
    }

    /// Loads every script in a sandbox of its own and looks for its `step`,
    /// without calling it. So a slip of the pen is found before the file is
    /// signed. An app has no use for this.
    ///
    /// Runs the scripts, and blocks for that long.
    pub fn try_load(&self) -> Result<(), BadPayload> {
        for script in &self.scripts {
            let loaded =
                Sandbox::new(sandbox_limits(&Limits::default())).and_then(|mut sandbox| {
                    sandbox.run(&script.source)?;
                    sandbox.eval(&format!("typeof {ENTRY}"))
                });
            match loaded {
                Ok(kind) if kind.as_str() == Some("function") => {}
                Ok(_) => return bad(format!("`{}` has no function `{ENTRY}`", script.id)),
                Err(e) => return bad(format!("`{}` can't be loaded: {e}", script.id)),
            }
        }
        Ok(())
    }

    pub(crate) fn scripts(&self) -> &[Arc<Script>] {
        &self.scripts
    }
}

fn bad<T>(why: impl Into<String>) -> Result<T, BadPayload> {
    Err(BadPayload(why.into()))
}

fn check(script: &Script) -> Result<(), BadPayload> {
    let id = &script.id;
    if id.is_empty() || id.len() > MAX_ID || !id.bytes().all(|b| b.is_ascii_graphic()) {
        return bad(format!("an id has 1 to {MAX_ID} visible ASCII characters"));
    }
    if id == PROTECTED_SERVICES {
        return bad(format!("no script can stand in for `{id}`"));
    }
    if script.links.is_empty() {
        return bad(format!("`{id}` takes no links"));
    }
    for list in [&script.links, &script.requests] {
        if list.len() > MAX_HOSTS {
            return bad(format!("`{id}` has more than {MAX_HOSTS} hosts in a list"));
        }
        let mut seen = HashSet::new();
        for host in list {
            if !hosts::is_host(host) {
                return bad(format!("`{id}`: {host:?} is not a host such as a.example"));
            }
            if !seen.insert(host) {
                return bad(format!("`{id}` lists {host} twice"));
            }
        }
    }
    if script.source.len() > MAX_SOURCE {
        return bad(format!("the source of `{id}` is over {MAX_SOURCE} bytes"));
    }
    Ok(())
}

/// Why the JSON of a file of scripts can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadPayload(String);

impl fmt::Display for BadPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a usable set of scripts: {}", self.0)
    }
}

impl std::error::Error for BadPayload {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    app: Option<App>,
    scripts: Vec<Script>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct App {
    from: Option<String>,
    before: Option<String>,
}

impl App {
    /// The first version, and the first that is too new.
    fn range(self) -> Result<(Option<Version>, Option<Version>), BadPayload> {
        let version = |text: Option<String>| match text {
            None => Ok(None),
            // The three numbers and nothing else, which `parse` alone allows.
            Some(text) => match text.parse::<Version>() {
                Ok(version) if version.to_string() == text => Ok(Some(version)),
                _ => bad(format!("{text:?} is not a version (1.2.3)")),
            },
        };
        match (version(self.from)?, version(self.before)?) {
            (None, None) => bad("`app` names no version"),
            (Some(from), Some(before)) if from >= before => {
                bad(format!("no version is from {from} and before {before}"))
            }
            range => Ok(range),
        }
    }
}

/// A file of scripts that passed every check. [`Scripts::open`] is the only
/// way to get one, and only scripts from one are ever run for a link.
#[derive(Debug, Clone, PartialEq)]
pub struct Scripts {
    serial: u64,
    payload: Payload,
}

impl Scripts {
    /// Checks a signed file and reads it. Runs nothing in it.
    ///
    /// `keys` are the public keys whose files are accepted; without any, every
    /// file is refused. `min_serial` is the highest serial number seen so far,
    /// so that nobody can bring back an old file. See
    /// [`allmedia_signed::verify`].
    pub fn open(bytes: &[u8], keys: &[PublicKey], min_serial: u64) -> Result<Self, Error> {
        let file = verify(bytes, Kind::Scripts, keys, min_serial).map_err(Error::Refused)?;
        Ok(Self {
            serial: file.serial(),
            payload: Payload::parse(file.payload()).map_err(Error::Payload)?,
        })
    }

    /// The number of the file. A newer one has a higher one.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    pub fn payload(&self) -> &Payload {
        &self.payload
    }
}

/// Why a file of scripts is not used.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// It is not a file to trust: not signed, not by the right key, for
    /// something else, or older than one that was seen before.
    Refused(Refusal),
    /// It is properly signed, but what it says can't be used.
    Payload(BadPayload),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(e) => e.fmt(f),
            Self::Payload(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn script(id: &str) -> Value {
        json!({
            "id": id,
            "links": ["a.example"],
            "requests": ["a.example", "api.b.example"],
            "source": "function step(input) { return {}; }",
        })
    }

    fn parse(json: &Value) -> Result<Payload, BadPayload> {
        Payload::parse(json.to_string().as_bytes())
    }

    /// The file with one script, in which `field` is `value`.
    fn with(field: &str, value: Value) -> Result<Payload, BadPayload> {
        let mut script = script("a");
        script[field] = value;
        parse(&json!({"scripts": [script]}))
    }

    #[test]
    fn scripts_and_versions_are_read() {
        let payload = parse(&json!({
            "app": {"from": "0.2.0", "before": "0.4.0"},
            "scripts": [script("a"), script("b")],
        }))
        .unwrap();
        assert_eq!(payload.ids().collect::<Vec<_>>(), ["a", "b"]);
        assert!(!payload.is_for_tests());
        for (version, inside) in [
            ("0.1.9", false),
            ("0.2.0", true),
            ("0.3.9", true),
            ("0.4.0", false),
        ] {
            assert_eq!(payload.is_for(version.parse().unwrap()), inside);
        }
        // Takes back all that an earlier file said.
        let none = parse(&json!({"scripts": []})).unwrap();
        assert_eq!(none.ids().count(), 0);
        assert!(none.is_for("0.0.0".parse().unwrap()));
        assert!(with("links", json!(["127.0.0.1"])).unwrap().is_for_tests());
        assert!(
            with("requests", json!(["127.0.0.1"]))
                .unwrap()
                .is_for_tests()
        );
    }

    #[test]
    fn another_shape_is_refused() {
        let good = script("a").to_string();
        for bad in [
            String::new(),
            "[]".into(),
            "{}".into(),
            r#"{"scripts": {}}"#.into(),
            r#"{"scripts": []} {}"#.into(),
            r#"{"scripts": [], "scripts": []}"#.into(),
            r#"{"scripts": [], "patches": {}}"#.into(),
            r#"{"scripts": [{}]}"#.into(),
            r#"{"scripts": [], "app": {}}"#.into(),
            r#"{"scripts": [], "app": {"from": "0.2"}}"#.into(),
            r#"{"scripts": [], "app": {"from": "0.2.0-beta"}}"#.into(),
            r#"{"scripts": [], "app": {"to": "0.2.0"}}"#.into(),
            r#"{"scripts": [], "app": {"from": "0.2.0", "before": "0.2.0"}}"#.into(),
            format!(r#"{{"scripts": [{good}, {good}]}}"#),
            format!(r#"{{"scripts": [{}]}}"#, good.replace("\"id\"", "\"name\"")),
            format!(
                r#"{{"scripts": [{}]}}"#,
                good.replacen('{', r#"{"id": "b","#, 1)
            ),
            format!(
                r#"{{"scripts": [{}]}}"#,
                good.replacen('{', r#"{"only_if": 1,"#, 1)
            ),
        ] {
            assert!(Payload::parse(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(Payload::parse(format!(r#"{{"scripts": [{good}]}}"#).as_bytes()).is_ok());
    }

    #[test]
    fn everything_has_a_largest_size() {
        let scripts = |count: usize| -> Value {
            let list: Vec<_> = (0..count).map(|i| script(&format!("s{i}"))).collect();
            json!({"scripts": list})
        };
        assert!(parse(&scripts(32)).is_ok());
        assert!(parse(&scripts(33)).is_err());

        let hosts = |count: usize| -> Value {
            (0..count).map(|i| json!(format!("h{i}.example"))).collect()
        };
        for list in ["links", "requests"] {
            assert!(with(list, hosts(32)).is_ok());
            assert!(with(list, hosts(33)).is_err());
            assert!(with(list, json!(["a.example", "a.example"])).is_err());
            assert!(with(list, json!(["https://a.example"])).is_err());
        }
        assert!(with("links", json!([])).is_err());
        assert!(with("requests", json!([])).is_ok());

        assert!(with("source", json!("x".repeat(128 * 1024))).is_ok());
        assert!(with("source", json!("x".repeat(128 * 1024 + 1))).is_err());
        assert!(with("id", json!("i".repeat(64))).is_ok());
        for id in ["", "a b", "é", &"i".repeat(65)] {
            assert!(with("id", json!(id)).is_err(), "{id:?}");
        }
    }

    #[test]
    fn no_script_speaks_for_protected_services() {
        let error = with("id", json!("streaming")).unwrap_err().to_string();
        assert!(error.contains("stand in"), "{error}");
    }

    #[test]
    fn a_script_without_a_step_is_found_before_it_is_signed() {
        for (source, right) in [
            ("function step(input) { return {}; }", true),
            ("const step = input => ({});", true),
            // It is not called.
            ("function step(input) { for (;;) {} }", true),
            ("function steps(input) { return {}; }", false),
            ("var step = 1;", false),
            ("function step(input) {", false),
            ("throw new Error('no')", false),
        ] {
            let loaded = with("source", json!(source)).unwrap().try_load();
            assert_eq!(loaded.is_ok(), right, "{source}: {loaded:?}");
        }
    }
}
