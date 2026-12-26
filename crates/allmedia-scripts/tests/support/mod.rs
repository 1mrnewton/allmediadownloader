//! Signed files made for one test, and the registry behind them.

#![allow(dead_code)]

use std::time::Duration;

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Registry, Url, host_matches,
    types::FileInfo,
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_scripts::{Limits, ScriptedExtractor, Scripts, Version, extractors, with_scripts};
use allmedia_signed::{Kind, SigningKey};
use serde_json::{Value, json};

/// A test key: it exists for the length of one test and signs nothing else.
pub fn test_key() -> SigningKey {
    SigningKey::from_pkcs8(&SigningKey::generate().unwrap()).unwrap()
}

pub fn app() -> Version {
    "0.3.0".parse().unwrap()
}

/// The payload with one script for the test server.
pub fn payload(source: &str) -> Value {
    json!({"scripts": [{
        "id": "site",
        "links": ["127.0.0.1"],
        "requests": ["127.0.0.1"],
        "source": source,
    }]})
}

pub fn open(payload: &Value) -> Scripts {
    let key = test_key();
    let file = key.sign(Kind::Scripts, 7, payload.to_string().as_bytes());
    Scripts::open(&file.unwrap(), &[key.public()], 7).unwrap()
}

/// The usual limits, with so much time that a slow machine changes nothing.
pub fn limits() -> Limits {
    Limits {
        step_time: Duration::from_secs(60),
        total_time: Duration::from_secs(600),
        ..Limits::default()
    }
}

/// The script alone, with nothing useful behind it.
pub fn script(source: &str, limits: Limits) -> ScriptedExtractor {
    let mut all = extractors(
        &open(&payload(source)),
        app(),
        &builtin("127.0.0.1"),
        limits,
    );
    assert_eq!(all.len(), 1);
    all.remove(0)
}

/// The registry an app would use.
pub fn registry(source: &str) -> Registry {
    let scripts = open(&payload(source));
    with_scripts(&scripts, app(), &builtin("127.0.0.1"), limits())
}

pub fn cx() -> ExtractCx {
    let config = NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    ExtractCx::new(Net::new(&config).unwrap())
}

pub fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

/// A registry with the extractor `site` for one host. Its answer is a file
/// named `built-in`.
pub fn builtin(host: &'static str) -> Registry {
    let mut registry = Registry::new();
    registry.add(BuiltIn { id: "site", host });
    registry
}

pub struct BuiltIn {
    pub id: &'static str,
    pub host: &'static str,
}

impl Extractor for BuiltIn {
    fn id(&self) -> &'static str {
        self.id
    }

    fn matches(&self, url: &Url) -> bool {
        host_matches(url, self.host)
    }

    fn extract<'a>(
        &'a self,
        _: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        let file = FileInfo::new(self.id, "built-in", url.clone(), url.clone());
        Box::pin(async { Ok(Extraction::File(Box::new(file))) })
    }
}

/// Whether the answer is the one of [`BuiltIn`].
pub fn is_built_in(result: &Result<Extraction, ExtractError>) -> bool {
    matches!(result, Ok(Extraction::File(file)) if file.name == "built-in")
}
